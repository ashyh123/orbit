//! Native keyboard hint mode (`Cmd+Shift+F`): overlays prefix-free
//! home-row badges on visible interactive elements without DevTools overhead.

use gpui::Context;

use super::BrowserWindow;

const SCRIPT: &str = include_str!("../page_scripts/hint_mode.js");
#[cfg_attr(not(test), allow(dead_code))]
pub const HINT_ALPHABET: &str = "asdfghjklqweruiopzxcvnm";

/// Generates up to `HINT_ALPHABET.len()^2` prefix-free 1–2 character hint
/// labels using home-row keys.
#[cfg_attr(not(test), allow(dead_code))]
pub fn generate_hint_labels(count: usize) -> Vec<String> {
    let chars: Vec<char> = HINT_ALPHABET.chars().collect();
    let n = chars.len();
    if count == 0 || n == 0 {
        return Vec::new();
    }
    if count <= n {
        return chars
            .into_iter()
            .take(count)
            .map(|c| c.to_string())
            .collect();
    }
    let target = count.min(n * n);
    let mut k = 1;
    while (n - k) + k * n < target && k < n {
        k += 1;
    }
    let single_count = n - k;
    let mut labels = Vec::with_capacity(target);
    for &c in &chars[..single_count] {
        if labels.len() == target {
            break;
        }
        labels.push(c.to_string());
    }
    'outer: for &prefix in &chars[single_count..] {
        for &suffix in &chars {
            if labels.len() == target {
                break 'outer;
            }
            labels.push(format!("{prefix}{suffix}"));
        }
    }
    labels
}

impl BrowserWindow {
    /// Toggles keyboard hint mode on the active webview.
    pub(super) fn toggle_hint_mode(&mut self, cx: &mut Context<Self>) {
        self.with_page(cx, |page| page.eval(SCRIPT));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn zero_count_produces_empty_labels() {
        assert!(generate_hint_labels(0).is_empty());
    }

    #[test]
    fn up_to_alphabet_size_uses_single_chars() {
        let labels = generate_hint_labels(10);
        assert_eq!(labels.len(), 10);
        assert!(labels.iter().all(|label| label.len() == 1));
    }

    #[test]
    fn labels_are_unique_prefix_free_and_one_to_two_chars() {
        for count in [1, 23, 24, 50, 120, 529] {
            let labels = generate_hint_labels(count);
            assert_eq!(labels.len(), count);
            let unique: HashSet<&str> = labels.iter().map(String::as_str).collect();
            assert_eq!(unique.len(), count);
            for (i, a) in labels.iter().enumerate() {
                assert!((1..=2).contains(&a.len()), "bad len for {a}");
                assert!(a.chars().all(|c| HINT_ALPHABET.contains(c)));
                for (j, b) in labels.iter().enumerate() {
                    if i != j {
                        assert!(!b.starts_with(a), "{a} is a prefix of {b}");
                    }
                }
            }
        }
    }
}
