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
    fn has(&self, tab: T) -> bool {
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

    /// The bar: one button a tab over the whole of `area`, in one row, or in two when there are more than
    /// three and room for both.
    pub fn draw(&self, canvas: &mut Canvas<'_>, (x, y, w, h): Rect, label: impl Fn(T) -> &'static str) -> Hits<T> {
        const GAP: u32 = 8;
        const TWO_ROWS: u32 = 60;
        let rows = if self.list.len() > 3 && h >= TWO_ROWS { 2 } else { 1 };
        let columns = self.list.len().div_ceil(rows).max(1);
        let (step, down) = ((w + GAP) / small(columns), (h + GAP) / small(rows));
        let mut hits = Hits::new();
        for (i, &tab) in self.list.iter().enumerate() {
            let r = (x + small(i % columns) * step, y + small(i / columns) * down, step.saturating_sub(GAP), down.saturating_sub(GAP));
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
        let mut tabs = Tabs::new(vec!["midi", "notes"], "camera");
        assert_eq!((tabs.open(), tabs.next()), ("camera", "midi"));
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

        let five = Tabs::new(vec!["a", "b", "c", "d", "e"], "a");
        let hits = five.draw(&mut Canvas::new(&mut [], 0), (10, 5, 180, 60), |t| t);
        assert_eq!([hits[0], hits[2], hits[3]], [((10, 5, 54, 26), "a"), ((134, 5, 54, 26), "c"), ((10, 39, 54, 26), "d")]);
        let low = five.draw(&mut Canvas::new(&mut [], 0), (10, 5, 192, 46), |t| t);
        assert_eq!(low[4], ((170, 5, 32, 46), "e"));
    }
}
