//! Selective saves combine one bin from one project with the rest of another.
//! Bin children are independent records even though Project represents them as a tree.
use crate::{EngineError, Result};
use filmcraft_project::{Bin, BinEntry, BinId, ItemId, ItemKind, MediaClip, Project, ProjectItem};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Member {
    Item(ItemId),
    Bin(BinId),
}

fn members(bin: &Bin) -> impl Iterator<Item = Member> + '_ {
    bin.children.iter().map(|c| match c {
        BinEntry::Item(i) => Member::Item(*i),
        BinEntry::Bin(b) => Member::Bin(b.id),
    })
}

#[derive(Default)]
struct Index<'a> {
    bins: BTreeMap<BinId, (&'a Bin, Option<BinId>)>,
    owners: BTreeMap<ItemId, BTreeSet<BinId>>,
}

impl<'a> Index<'a> {
    fn new(root: &'a Bin) -> Self {
        let mut index = Self::default();
        let mut pending = vec![(root, None)];
        while let Some((bin, parent)) = pending.pop() {
            index.bins.insert(bin.id, (bin, parent));
            for entry in &bin.children {
                match entry {
                    BinEntry::Bin(b) => pending.push((b, Some(bin.id))),
                    BinEntry::Item(i) => {
                        index.owners.entry(*i).or_default().insert(bin.id);
                    }
                }
            }
        }
        index
    }
}

pub(super) struct Status {
    pub bins: BTreeSet<BinId>,
    pub settings: bool,
    pub unfiled: bool,
}

impl Status {
    pub fn dirty(&self) -> bool {
        self.settings || self.unfiled || !self.bins.is_empty()
    }
}

// Only the values actually observed by the background watcher are exempt from dirty tracking.
// Keep the disk baseline intact so an ordinary save can still persist the refreshed metadata.
pub(crate) type Rereads = BTreeMap<ItemId, Reread>;

pub(crate) struct Reread {
    source: filmcraft_project::MediaRef,
    raw: Option<filmcraft_media::raw::RawSettings>,
    info: filmcraft_media::MediaInfo,
    identity: Option<filmcraft_project::MediaIdentity>,
    read: Option<filmcraft_project::FileRecord>,
}

impl From<&MediaClip> for Reread {
    fn from(m: &MediaClip) -> Self {
        Self { source: m.media.clone(), raw: m.interpret.raw, info: m.info.clone(), identity: m.identity, read: m.last_read.clone() }
    }
}

impl Reread {
    pub(super) fn matches(&self, m: &MediaClip) -> bool {
        self.source == m.media && self.raw == m.interpret.raw && self.info == m.info && self.identity == m.identity && self.read == m.last_read
    }

    // Only bring the metadata along with the exact read the watcher supplied.
    // A relink, a different RAW decode or a different sequence rate may use the same item ID.
    pub(crate) fn restore(&self, m: &mut MediaClip) {
        if self.read != m.last_read || self.source != m.media || self.raw != m.interpret.raw || self.info.kind != m.info.kind {
            return;
        }
        if self.info.kind == filmcraft_media::MediaKind::ImageSequence
            && self.info.video.as_ref().map(|v| v.frame_rate) != m.info.video.as_ref().map(|v| v.frame_rate)
        {
            return;
        }
        m.info.clone_from(&self.info);
        m.identity = self.identity;
    }
}

fn same_edit(old: Option<&ProjectItem>, new: Option<&ProjectItem>, rereads: &Rereads) -> bool {
    if old == new {
        return true;
    }
    let (Some(old), Some(new)) = (old, new) else { return false };
    let Some(seen) = rereads.get(&new.id) else { return false };
    if !new.as_media().is_some_and(|m| seen.matches(m)) {
        return false;
    }
    let mut expected = old.clone();
    let Some(m) = expected.as_media_mut() else { return false };
    m.last_read.clone_from(&seen.read);
    m.info.clone_from(&seen.info);
    m.identity = seen.identity;
    expected == *new
}

pub(super) fn status(before: &Project, after: &Project, rereads: &Rereads) -> Status {
    let old = Index::new(&before.root);
    let new = Index::new(&after.root);
    let mut bins = BTreeSet::new();
    for (&id, &(bin, parent)) in &old.bins {
        if !new.bins.get(&id).is_some_and(|(b, p)| *p == parent && b.name == bin.name && members(bin).eq(members(b))) {
            bins.insert(id);
        }
    }
    bins.extend(new.bins.keys().filter(|id| !old.bins.contains_key(id)));
    let mut unfiled = false;
    // Deleting a project item can leave attached metadata behind. It still
    // belongs to the document even if the item is absent on both sides.
    let keys = |p: &'_ Project| -> BTreeSet<ItemId> {
        p.items.keys().chain(p.transcripts.keys()).chain(p.narrations.keys()).chain(p.source_graphics.keys()).copied().collect()
    };
    for id in keys(before).union(&keys(after)) {
        if !same_edit(before.items.get(id), after.items.get(id), rereads)
            || before.transcripts.get(id) != after.transcripts.get(id)
            || before.narrations.get(id) != after.narrations.get(id)
            || before.source_graphics.get(id) != after.source_graphics.get(id)
        {
            let owners = [old.owners.get(id), new.owners.get(id)];
            unfiled |= owners == [None, None];
            bins.extend(owners.into_iter().flatten().flatten());
        }
    }
    let settings = before.name != after.name
        || before.notes != after.notes
        || before.settings != after.settings
        || before.luts != after.luts
        || before.custom_colors != after.custom_colors
        || before.custom_color_names != after.custom_color_names
        || before.search_bins != after.search_bins;
    Status { bins, settings, unfiled }
}

fn conflict(reason: &str) -> EngineError {
    EngineError::Other(format!("cannot save this bin on its own: {reason}"))
}

fn direct_items(bin: Option<&Bin>) -> impl Iterator<Item = ItemId> + '_ {
    bin.into_iter().flat_map(members).filter_map(|m| if let Member::Item(id) = m { Some(id) } else { None })
}

fn copy_item(project: &mut Project, from: &Project, id: ItemId) {
    fn copy_entry<T: Clone>(target: &mut BTreeMap<ItemId, T>, from: &BTreeMap<ItemId, T>, id: ItemId) {
        if let Some(value) = from.get(&id) {
            target.insert(id, value.clone());
        } else {
            target.remove(&id);
        }
    }
    copy_entry(&mut project.saved_media_paths, &from.saved_media_paths, id);
    copy_entry(&mut project.items, &from.items, id);
    copy_entry(&mut project.transcripts, &from.transcripts, id);
    copy_entry(&mut project.source_graphics, &from.source_graphics, id);
    copy_entry(&mut project.narrations, &from.narrations, id);
}

/// Only IDs transferred out of another item by the pending edit can be duplicated by a split.
/// A link number or marker already shared in the working project is not a new collision.
fn split_ownership(saved: &Project, working: &Project, ids: &BTreeSet<ItemId>) -> bool {
    let mut selected = std::collections::HashSet::new();
    let mut previous = std::collections::HashSet::new();
    for id in ids {
        let Some(item) = working.item(*id) else { continue };
        let old = saved.item(*id);
        if old == Some(item) {
            continue;
        }
        // An existing shared link can lose its other endpoint in a pending edit.
        // Only newly acquired IDs could duplicate an owner left on disk.
        previous.clear();
        if let Some(old) = old {
            old.kind.visit_ids(|n| {
                previous.insert(n);
            });
        }
        item.kind.visit_ids(|n| {
            if !previous.contains(&n) {
                selected.insert(n);
            }
        });
    }
    if selected.is_empty() {
        return false;
    }
    let mut retained = previous;
    for (&id, old) in &saved.items {
        if ids.contains(&id) || working.item(id) == Some(old) {
            continue;
        }
        retained.clear();
        if let Some(current) = working.item(id) {
            current.kind.visit_ids(|n| {
                retained.insert(n);
            });
        }
        let mut collision = false;
        old.kind.visit_ids(|n| collision |= selected.contains(&n) && !retained.contains(&n));
        if collision {
            return true;
        }
    }
    false
}

// A source and consumers can change together even if their IDs and membership stay fixed.
// Check both directions, including indirect media references through subclips and script takes.
fn check_dependencies(saved: &Project, working: &Project, next: &Project, ids: &BTreeSet<ItemId>, rereads: &Rereads) -> Result<()> {
    let mut changed = BTreeSet::new();
    for (&id, old) in &saved.items {
        let Some(current) = working.item(id) else { continue };
        // Match dirty tracking: metadata refreshed by the watcher alone is not a relink.
        let media_changed = old.as_media().zip(current.as_media()).is_some_and(|(a, b)| {
            a.media != b.media || a.offline != b.offline || ((a.info != b.info || a.identity != b.identity) && !same_edit(Some(old), Some(current), rereads))
        });
        if media_changed || saved.source_graphics.get(&id) != working.source_graphics.get(&id) {
            changed.insert(id);
        }
    }
    for item in next.items.values() {
        // Some legacy projects keep a subclip after its master was deleted. Preserve such
        // references only if already present on disk and missing in the working project too.
        let mut prior = None;
        let mut error = None;
        item.visit_source_items(|source| {
            if next.item(source).is_some() {
                return;
            }
            if working.item(source).is_some_and(|s| matches!(s.kind, ItemKind::Graphic { .. })) {
                error = Some(conflict("the new graphic source is outside this bin. Use Save to save the whole project"));
            } else if saved.item(source).is_some()
                || working.item(source).is_some()
                || !prior
                    .get_or_insert_with(|| {
                        let mut existing = BTreeSet::new();
                        if let Some(old) = saved.item(item.id) {
                            old.visit_source_items(|id| {
                                existing.insert(id);
                            });
                        }
                        existing
                    })
                    .contains(&source)
            {
                error = Some(conflict("a required project item would be missing. Use Save to save the whole project"));
            }
        });
        if let Some(e) = error {
            return Err(e);
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    // Outside the selected bin, the published cut still contains any clips that were
    // removed or replaced only in memory. Check the references that would reopen.
    for (&id, item) in &next.items {
        if saved.item(id) == working.item(id) {
            continue;
        }
        let mut split = false;
        item.visit_source_items(|source| {
            let root = next.resolve_media(source).map_or(source, |m| m.0);
            split |= changed.contains(&root) && ids.contains(&root) != ids.contains(&id);
        });
        if split {
            return Err(conflict("a source and its uses have pending changes across bins. Use Save to save the whole project"));
        }
    }
    Ok(())
}

/// `saved` with the bin `id` and its direct items as `working` has them. Bins inside it keep their
/// saved contents.
pub(super) fn with_saved_bin(saved: &Project, working: &Project, id: BinId, rereads: &Rereads) -> Result<Project> {
    let old = Index::new(&saved.root);
    let new = Index::new(&working.root);
    let dest = old.bins.get(&id).copied();
    let src = new.bins.get(&id).copied();
    if dest.is_some() && src.is_some() && dest.map(|b| b.1) != src.map(|b| b.1) {
        return Err(conflict("the bin was moved between parents"));
    }
    let dst_bin = dest.map(|b| b.0);
    let src_bin = src.map(|b| b.0);
    let mut next = saved.clone();
    let ids: BTreeSet<_> = direct_items(dst_bin).chain(direct_items(src_bin)).collect();
    for &item in &ids {
        if (saved.items.contains_key(&item) && !old.owners.get(&item).is_some_and(|bins| bins.len() == 1 && bins.contains(&id)))
            || (working.items.contains_key(&item) && !new.owners.get(&item).is_some_and(|bins| bins.len() == 1 && bins.contains(&id)))
        {
            return Err(conflict("an item was moved between bins or is shared with unfiled work"));
        }
        copy_item(&mut next, working, item);
    }
    // Nesting moves a clip and its transitions without changing their IDs. Saving
    // the new nest alone must not leave them in the saved source sequence too.
    if split_ownership(saved, working, &ids) {
        return Err(conflict("items in different bins would share IDs. Use Save to save the whole project"));
    }
    let new_children = src_bin.into_iter().flat_map(members).filter(|m| matches!(m, Member::Bin(_))).collect::<BTreeSet<_>>();
    if dst_bin.into_iter().flat_map(members).any(|m| matches!(m, Member::Bin(_)) && !new_children.contains(&m)) {
        return Err(conflict("a child bin was moved or deleted. Use Save to save the whole project"));
    }
    if let Some(source) = src_bin {
        let mut replacement = Bin { id, name: source.name.clone(), children: Vec::with_capacity(source.children.len()) };
        for entry in &source.children {
            replacement.children.push(match entry {
                BinEntry::Item(i) => BinEntry::Item(*i),
                BinEntry::Bin(b) => match old.bins.get(&b.id) {
                    Some((existing, Some(parent))) if *parent == id => BinEntry::Bin((*existing).clone()),
                    Some(_) => return Err(conflict("a child bin was moved between parents")),
                    // Creating a child is a separate edit. An explicit save of that
                    // child inserts it relative to the saved siblings below.
                    None => continue,
                },
            });
        }
        if let Some(bin) = next.root.find_bin_mut(id) {
            *bin = replacement;
        } else {
            let parent = src.and_then(|b| b.1).and_then(|p| next.root.find_bin_mut(p)).ok_or_else(|| conflict("save the parent bin first"))?;
            // Insert relative to the closest surviving following sibling. Other pending
            // rearrangements in the parent must not leak into this save.
            let siblings = new.bins.get(&parent.id).ok_or_else(|| conflict("missing parent bin"))?.0;
            let positions: BTreeMap<_, _> = members(parent).enumerate().map(|(i, m)| (m, i)).collect();
            let at = members(siblings).skip_while(|m| *m != Member::Bin(id)).skip(1).find_map(|m| positions.get(&m).copied()).unwrap_or(parent.children.len());
            parent.children.insert(at, BinEntry::Bin(replacement));
        }
    } else if dst_bin.is_some() {
        next.root.remove_bin(id).ok_or_else(|| conflict("cannot remove the project root"))?;
    }

    check_dependencies(saved, working, &next, &ids, rereads)?;
    if saved.luts != working.luts {
        for seq in next.sequences().filter_map(|item| item.as_sequence()) {
            let tracks = seq.all_tracks().chain(&seq.submix_tracks);
            let effects = tracks.flat_map(|track| track.effects.iter().chain(track.items.iter().flat_map(|clip| &clip.effects))).chain(&seq.master_effects);
            validate_luts(&next, effects)?;
        }
        validate_luts(&next, next.source_graphics.values().flat_map(|g| &g.layers))?;
    }
    if next.nest_cycle().is_some() {
        return Err(conflict("the combined timelines would form a cycle"));
    }
    next.next_id = next.next_id.max(working.next_id).max(next.max_id().saturating_add(1));
    if next.next_id > Project::MAX_NEXT_ID {
        return Err(conflict("project ID limit reached"));
    }
    Ok(next)
}

fn validate_luts<'a>(project: &Project, effects: impl Iterator<Item = &'a filmcraft_project::EffectInstance>) -> Result<()> {
    use filmcraft_project::ParamValue;
    for effect in effects.filter(|effect| effect.effect == "lumetri") {
        for name in ["input_lut", "look_lut"] {
            if let Some(param) = effect.params.get(name) {
                for value in std::iter::once(&param.value).chain(param.keyframes.iter().map(|k| &k.value)) {
                    if let ParamValue::Text(text) = value
                        && let Some(id) = text.strip_prefix("lib:")
                        && !project.luts.iter().any(|lut| lut.id == id)
                    {
                        return Err(conflict("a required project LUT would be missing"));
                    }
                }
            }
        }
    }
    Ok(())
}
