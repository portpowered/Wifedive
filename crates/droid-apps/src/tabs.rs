//! The tabs of a panel: which there are, which one is open, and the bar to switch with.

use crate::canvas::{Canvas, Hits, MINT, Rect};
use crate::small;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tabs<T> {
    list: Vec<T>,
    open: T,
}

impl<T: Copy + PartialEq> Tabs<T> {
    /// The tabs in the order of the bar. `open` is put first when it is not among them.
    #[must_use]
    pub fn new(mut list: Vec<T>, open: T) -> Self {
        if !list.contains(&open) {
            list.insert(0, open);
        }
        Self { list, open }
    }

    #[must_use]
    pub fn open(&self) -> T {
        self.open
    }

    #[must_use]
    pub fn has(&self, tab: T) -> bool {
        self.list.contains(&tab)
    }

    /// The tab after the open one, round to the first.
    #[must_use]
    pub fn next(&self) -> T {
        let i = self.list.iter().position(|t| *t == self.open).unwrap_or_default();
        self.list[(i + 1) % self.list.len()]
    }

    /// Opens `tab`. `true` when another one was open: the program then ends what the old tab holds.
    pub fn switch(&mut self, tab: T) -> bool {
        let changed = self.open != tab && self.has(tab);
        if changed {
            self.open = tab;
        }
        changed
    }

    /// The bar: one button a tab, side by side over the width of `area`.
    pub fn draw(&self, canvas: &mut Canvas<'_>, (x, y, w, h): Rect, label: impl Fn(T) -> &'static str) -> Hits<T> {
        const GAP: u32 = 8;
        let step = (w + GAP) / small(self.list.len()).max(1);
        let mut hits = Hits::new();
        for (i, &tab) in self.list.iter().enumerate() {
            let r = (x + small(i) * step, y, step.saturating_sub(GAP), h);
            canvas.button(r, label(tab), (tab == self.open).then_some(MINT));
            hits.push((r, tab));
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_switch_and_go_round() {
        let mut tabs = Tabs::new(vec!["piano", "notes"], "camera");
        assert_eq!((tabs.open(), tabs.next()), ("camera", "piano"));
        assert!(tabs.switch("notes") && !tabs.switch("notes"));
        assert!(!tabs.switch("lights"), "a tab the program does not offer");
        assert_eq!((tabs.open(), tabs.next()), ("notes", "camera"));
    }

    #[test]
    fn the_bar_fills_its_area_with_one_region_a_tab() {
        let tabs = Tabs::new(vec!["a", "b", "c"], "b");
        let mut px = vec![0; 200 * 40 * 4];
        let hits = tabs.draw(&mut Canvas::new(&mut px, 200), (10, 5, 180, 30), |t| t);
        assert_eq!(hits, [((10, 5, 54, 30), "a"), ((72, 5, 54, 30), "b"), ((134, 5, 54, 30), "c")]);
        let at = |x: usize| px[(6 * 200 + x) * 4..][..4].to_vec();
        assert_eq!(at(73), MINT);
        assert_ne!(at(11), MINT);
    }
}
