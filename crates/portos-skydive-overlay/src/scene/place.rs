//! Where new ink lands among the old ([`crate::group`]): a label written over an earlier label
//! replaces it, and the ink joins the groups it is near, merging them into the oldest.

use std::collections::BTreeSet;

use super::{Item, Kind, Scene};
use crate::group::{Bounds, GroupId};
use crate::text::Glyphs;

impl<G: Glyphs> Scene<G> {
    /// Places `item` among the ink already drawn before it is pushed: removes the labels it is
    /// written over (when it is a label), then sets its group: the oldest group with an item near
    /// it, with every other group near it merged in, or `fresh` when none is near.
    pub(super) fn place(&mut self, item: &mut Item, fresh: GroupId) {
        let Some(b) = Bounds::of_item(item) else { return };
        if item.kind == Kind::Text {
            self.overwrite(b);
        }
        item.group = Some(self.join(b, fresh));
    }

    /// Removes the labels a label in `b` is written over.
    fn overwrite(&mut self, b: Bounds) {
        let under = |i: &Item| i.kind == Kind::Text && Bounds::of_item(i).is_some_and(|o| b.over(o));
        if self.items.iter().any(under) {
            self.items.retain(|i| !under(i));
            self.recount();
        }
    }

    /// The group ink in `b` joins, merging the groups near it into the oldest.
    fn join(&mut self, b: Bounds, fresh: GroupId) -> GroupId {
        let near: BTreeSet<GroupId> =
            self.items.iter().filter_map(|i| Some((i.group?, Bounds::of_item(i)?))).filter(|(_, o)| b.near(*o)).map(|(g, _)| g).collect();
        let Some(&oldest) = near.first() else { return fresh };
        for item in &mut self.items {
            if item.group.is_some_and(|g| near.contains(&g)) {
                item.group = Some(oldest);
            }
        }
        oldest
    }
}
