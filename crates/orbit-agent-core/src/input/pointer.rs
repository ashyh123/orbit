//! Button masks and pointer motion for DevTools input events.

pub fn button_bitmask(button: &str) -> i64 {
    match button {
        "left" => 1,
        "right" => 2,
        "middle" => 4,
        _ => 1,
    }
}

pub fn interpolate_drag_points(
    start: (f64, f64),
    end: (f64, f64),
    steps: usize,
) -> Vec<(f64, f64)> {
    let steps = steps.clamp(1, 50);
    (1..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            (
                start.0 + (end.0 - start.0) * t,
                start.1 + (end.1 - start.1) * t,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_interpolation_clamps_steps_and_ends_at_target() {
        let pts = interpolate_drag_points((0.0, 0.0), (100.0, 200.0), 4);
        assert_eq!(pts.len(), 4);
        assert_eq!(pts[0], (25.0, 50.0));
        assert_eq!(pts[1], (50.0, 100.0));
        assert_eq!(pts[2], (75.0, 150.0));
        assert_eq!(pts[3], (100.0, 200.0));

        // Clamps 0 -> 1 and 100 -> 50.
        let one = interpolate_drag_points((10.0, 20.0), (30.0, 40.0), 0);
        assert_eq!(one, vec![(30.0, 40.0)]);
        let fifty = interpolate_drag_points((0.0, 0.0), (50.0, 100.0), 100);
        assert_eq!(fifty.len(), 50);
        assert_eq!(*fifty.last().unwrap(), (50.0, 100.0));
    }
}
