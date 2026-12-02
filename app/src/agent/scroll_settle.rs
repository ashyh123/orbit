//! Waiting for a wheel scroll to land before reporting on it.
//!
//! `Input.dispatchMouseEvent` with `mouseWheel` answers before the compositor
//! has applied the scroll and synced it to the page's main thread, so a
//! snapshot taken right after it still shows the old position. [`page`]
//! samples the scroll offsets of every scroller under the wheel (innermost
//! first, the window last) before dispatching, then polls them;
//! [`ScrollWatch`] decides from those samples when the scroll has settled.
//!
//! [`page`]: super::page

use std::time::Duration;

/// Time between two samples: about two frames at 60Hz.
pub const POLL: Duration = Duration::from_millis(25);
/// Consecutive unchanged samples (after the first change) that count as
/// settled, so a smooth scroll is followed to its end.
const STABLE_POLLS: u32 = 2;
/// How long to wait for the first change before deciding the scroller was
/// already as far as it goes.
const UNMOVED_GRACE: Duration = Duration::from_millis(250);
/// The longest the whole wait may take.
const SETTLE_LIMIT: Duration = Duration::from_millis(1000);
/// Offsets closer than this count as equal.
const EPSILON: f64 = 0.01;

/// How a watched scroll ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Settle {
    /// It moved and then held still.
    Settled,
    /// Nothing moved within the grace period.
    Unmoved,
    /// It was still moving when the wait ran out.
    StillMoving,
}

/// What a watched scroll did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollReport {
    pub settle: Settle,
    /// How far the innermost scroller that moved went, `(dx, dy)`.
    pub moved: (f64, f64),
    /// Where that scroller is now, `(x, y)`; the window's offsets when
    /// nothing moved.
    pub position: (f64, f64),
}

/// Follows samples of scroll offsets, laid out as `[x0, y0, x1, y1, ...]`
/// from the innermost scroller out to the window.
#[derive(Debug)]
pub struct ScrollWatch {
    baseline: Vec<f64>,
    last: Vec<f64>,
    moved: bool,
    stable: u32,
}

impl ScrollWatch {
    pub fn new(baseline: Vec<f64>) -> Self {
        Self {
            last: baseline.clone(),
            baseline,
            moved: false,
            stable: 0,
        }
    }

    /// Takes a sample taken `elapsed` after the wheel was dispatched, and
    /// answers once the wait is over.
    pub fn observe(&mut self, sample: Vec<f64>, elapsed: Duration) -> Option<ScrollReport> {
        let was_moved = self.moved;
        if !same(&sample, &self.baseline) {
            self.moved = true;
        }
        if was_moved && same(&sample, &self.last) {
            self.stable += 1;
        } else {
            self.stable = 0;
        }
        self.last = sample;
        let settle = if self.moved && self.stable >= STABLE_POLLS {
            Settle::Settled
        } else if !self.moved && elapsed >= UNMOVED_GRACE {
            Settle::Unmoved
        } else if elapsed >= SETTLE_LIMIT {
            Settle::StillMoving
        } else {
            return None;
        };
        Some(self.report(settle))
    }

    fn report(&self, settle: Settle) -> ScrollReport {
        let pairs = self
            .baseline
            .as_chunks::<2>()
            .0
            .iter()
            .zip(self.last.as_chunks::<2>().0.iter());
        let mut window = (0., 0.);
        for (before, after) in pairs {
            window = (after[0], after[1]);
            let delta = (after[0] - before[0], after[1] - before[1]);
            if delta.0.abs() >= 0.5 || delta.1.abs() >= 0.5 {
                return ScrollReport {
                    settle,
                    moved: delta,
                    position: window,
                };
            }
        }
        ScrollReport {
            settle,
            moved: (0., 0.),
            position: window,
        }
    }
}

fn same(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < EPSILON)
}

/// The reply for a wheel scroll of `subject` (an element's name, or `None`
/// for the page) by `amount` pixels toward `direction`.
pub fn describe(
    subject: Option<&str>,
    direction: &str,
    amount: f64,
    report: Option<ScrollReport>,
) -> String {
    let subject = subject.map(|name| format!(" {name}")).unwrap_or_default();
    let Some(report) = report else {
        return format!("Scrolled{subject} {direction} by {amount} pixels.");
    };
    let horizontal = matches!(direction, "left" | "right");
    let (moved, now) = if horizontal {
        (report.moved.0.abs(), report.position.0)
    } else {
        (report.moved.1.abs(), report.position.1)
    };
    let (moved, now) = (moved.round(), now.round());
    match report.settle {
        Settle::Unmoved => format!(
            "Tried to scroll{subject} {direction} by {amount} pixels, but nothing moved; it is likely already as far {direction} as it goes."
        ),
        Settle::StillMoving => format!(
            "Scrolled{subject} {direction}; it was still moving after {}ms ({moved} of {amount} pixels so far, now at {now}).",
            SETTLE_LIMIT.as_millis()
        ),
        Settle::Settled if (moved - amount).abs() <= 1. => {
            format!("Scrolled{subject} {direction} by {amount} pixels (now at {now}).")
        }
        Settle::Settled => format!(
            "Scrolled{subject} {direction} by {moved} of the {amount} pixels asked for (now at {now})."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Feeds samples one `POLL` apart and returns the report plus how many
    /// samples it took.
    fn run(baseline: &[f64], samples: &[&[f64]]) -> Option<(ScrollReport, usize)> {
        let mut watch = ScrollWatch::new(baseline.to_vec());
        for (i, sample) in samples.iter().enumerate() {
            let elapsed = POLL * (i as u32 + 1);
            if let Some(report) = watch.observe(sample.to_vec(), elapsed) {
                return Some((report, i + 1));
            }
        }
        None
    }

    #[test]
    fn waits_for_a_late_scroll_then_reports_where_it_landed() {
        let (report, taken) = run(
            &[0., 0.],
            &[&[0., 0.], &[0., 1500.], &[0., 1500.], &[0., 1500.]],
        )
        .unwrap();
        assert_eq!(report.settle, Settle::Settled);
        assert_eq!(report.moved, (0., 1500.));
        assert_eq!(report.position, (0., 1500.));
        assert_eq!(taken, 4);
    }

    #[test]
    fn follows_a_smooth_scroll_to_its_end() {
        let (report, taken) = run(
            &[0., 0.],
            &[
                &[0., 200.],
                &[0., 700.],
                &[0., 700.],
                &[0., 1200.],
                &[0., 1500.],
                &[0., 1500.],
                &[0., 1500.],
            ],
        )
        .unwrap();
        assert_eq!(report.settle, Settle::Settled);
        assert_eq!(report.moved.1, 1500.);
        assert_eq!(taken, 7);
    }

    #[test]
    fn gives_up_promptly_when_nothing_can_move() {
        let still: &[f64] = &[0., 4000.];
        let samples = vec![still; 40];
        let (report, taken) = run(still, &samples).unwrap();
        assert_eq!(report.settle, Settle::Unmoved);
        assert_eq!(report.moved, (0., 0.));
        assert_eq!(report.position, (0., 4000.));
        assert!(POLL * taken as u32 <= UNMOVED_GRACE + POLL);
    }

    #[test]
    fn stops_at_the_limit_while_still_moving() {
        let mut watch = ScrollWatch::new(vec![0., 0.]);
        let mut y = 0.;
        let mut answer = None;
        for i in 1..=100u32 {
            y += 10.;
            answer = watch.observe(vec![0., y], POLL * i);
            if answer.is_some() {
                assert!(POLL * i >= SETTLE_LIMIT);
                break;
            }
        }
        let report = answer.unwrap();
        assert_eq!(report.settle, Settle::StillMoving);
        assert!(report.moved.1 > 0.);
    }

    #[test]
    fn reports_the_innermost_scroller_that_moved() {
        // A container that moved inside a window that did not.
        let (report, _) = run(
            &[0., 0., 0., 300.],
            &[
                &[0., 400., 0., 300.],
                &[0., 400., 0., 300.],
                &[0., 400., 0., 300.],
            ],
        )
        .unwrap();
        assert_eq!(report.moved, (0., 400.));
        assert_eq!(report.position, (0., 400.));
        // A container at its end that chained the scroll to the window.
        let (report, _) = run(
            &[0., 900., 0., 0.],
            &[
                &[0., 900., 0., 250.],
                &[0., 900., 0., 250.],
                &[0., 900., 0., 250.],
            ],
        )
        .unwrap();
        assert_eq!(report.moved, (0., 250.));
        assert_eq!(report.position, (0., 250.));
    }

    #[test]
    fn a_changed_chain_length_counts_as_movement() {
        let mut watch = ScrollWatch::new(vec![0., 0.]);
        assert!(watch.observe(vec![0., 0., 0., 0.], ms(25)).is_none());
        assert!(watch.moved);
    }

    #[test]
    fn describes_each_ending() {
        let settled = |moved: f64, now: f64| ScrollReport {
            settle: Settle::Settled,
            moved: (0., moved),
            position: (0., now),
        };
        assert_eq!(
            describe(None, "down", 1500., None),
            "Scrolled down by 1500 pixels."
        );
        assert_eq!(
            describe(None, "down", 1500., Some(settled(1500., 1500.))),
            "Scrolled down by 1500 pixels (now at 1500)."
        );
        assert_eq!(
            describe(Some("list"), "down", 1500., Some(settled(620.4, 3620.))),
            "Scrolled list down by 620 of the 1500 pixels asked for (now at 3620)."
        );
        assert_eq!(
            describe(None, "up", 600., Some(settled(-600., 0.))),
            "Scrolled up by 600 pixels (now at 0)."
        );
        let unmoved = ScrollReport {
            settle: Settle::Unmoved,
            moved: (0., 0.),
            position: (0., 0.),
        };
        assert!(describe(None, "up", 600., Some(unmoved)).contains("nothing moved"));
        let sideways = ScrollReport {
            settle: Settle::StillMoving,
            moved: (300., 0.),
            position: (300., 0.),
        };
        assert!(describe(None, "right", 600., Some(sideways)).contains("300 of 600"));
    }
}
