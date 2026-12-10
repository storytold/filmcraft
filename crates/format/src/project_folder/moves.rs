//! A sequence moved between bins when its two sides are saved separately.
//!
//! Saving the destination gives it the sequence's id, so every timeline that uses the sequence
//! follows the saved cut. The source bin's side isn't saved yet, so its record still lists that
//! id, for the cut as it was. That cut is kept as a copy, an item like any other with ids of its
//! own, and a [`BinCopy`] has the bin's entry read as it. The bin's record isn't rewritten.
//!
//! Saving the source bin's removal first keeps a [`MoveBackup`] of the cut that left it.
use super::invalid;
use filmcraft_project::{ItemId, Project};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io;

/// The stored entry `original` of bin `bin` reads as the item `copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BinCopy {
    pub bin: u64,
    pub original: u64,
    pub copy: u64,
}

/// Where a sequence can be recovered from after it left the bin `source`. The revision that holds
/// this recorded the move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBackup {
    pub source: u64,
    pub destination: u64,
    pub sequence: u64,
    /// The cut as it left: a revision for [`super::rescue`] and [`super::restore_copy`].
    pub snapshot: String,
    /// The revision that last saved it in `source`.
    pub saved_source: String,
}

/// Refuse a copy in `project` that shares an id, such as a clip's, with another item. Commands find
/// clips by id, so an edit to one cut would act on the other.
pub(super) fn check_copies(project: &Project, copies: &[BinCopy]) -> io::Result<()> {
    if copies.is_empty() {
        return Ok(());
    }
    let (mut owners, mut shared) = (HashMap::new(), false);
    for copy in copies.iter().filter_map(|copy| project.item(ItemId(copy.copy))) {
        copy.kind.visit_ids(|id| _ = owners.insert(id, copy.id));
    }
    // An id of two copies is there as the last one's.
    for item in project.items.values() {
        item.kind.visit_ids(|id| shared |= owners.get(&id).is_some_and(|owner| *owner != item.id));
    }
    if shared { Err(invalid("a moved sequence's copy needs ids of its own")) } else { Ok(()) }
}

#[derive(Clone, Copy)]
pub(super) enum Side {
    /// Bin entries as stored, under the moved sequence's id.
    Stored,
    /// Bin entries as read, under the copy's id.
    Read,
}

/// Rename the entries of `bins` that `copies` names to their ids on the other side, `to`.
pub(super) fn rename_entries(bins: &mut BTreeMap<u64, Value>, copies: &[BinCopy], to: Side) -> io::Result<()> {
    // One pass over each bin, however many of its entries are copies.
    let mut renames: BTreeMap<u64, BTreeMap<u64, (u64, usize)>> = BTreeMap::new();
    for copy in copies {
        let (from, to) = match to {
            Side::Stored => (copy.copy, copy.original),
            Side::Read => (copy.original, copy.copy),
        };
        if renames.entry(copy.bin).or_default().insert(from, (to, 0)).is_some() || from == to {
            return Err(invalid("ambiguous moved sequence in saved bin"));
        }
    }
    for (bin, mut entries) in renames {
        let children = bins.get_mut(&bin).and_then(|bin| bin.get_mut("children")).and_then(Value::as_array_mut);
        for entry in children.ok_or_else(|| invalid("missing saved source bin"))?.iter_mut().filter_map(|child| child.get_mut("Item")) {
            if let Some((to, found)) = entry.as_u64().and_then(|id| entries.get_mut(&id)) {
                *entry = (*to).into();
                *found += 1;
            }
        }
        if entries.values().any(|(_, found)| *found != 1) {
            return Err(invalid("missing or repeated moved sequence in saved bin"));
        }
    }
    Ok(())
}
