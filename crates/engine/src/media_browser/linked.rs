//! A linked bin is refreshed only on request. Inspect the folder through the host, then
//! install new references in one edit. Relinking checks the whole set before changing its root.
use super::{FOLDER_IMPORT_MAX_FOLDERS, Folder, base_name, path_key, walk_folder};
use crate::commands::{bad, file_item, str_p, u64_p};
use crate::{Result, Session, relink as media_relink};
use filmcraft_project::{Bin, BinEntry, BinId, ItemId, ItemKind, Label, MediaRef, Project};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LINK: &str = "project.linkFolder";
const REFRESH: &str = "project.refreshFolder";
const RELINK: &str = "project.relinkFolder";

fn bin<'a>(s: &'a Session, p: &Value, cmd: &'static str) -> Result<&'a Bin> {
    u64_p(p, "bin").and_then(|id| s.project.root.find_bin(BinId(id))).ok_or_else(|| bad(cmd, "choose an existing bin"))
}

fn chosen_folder(s: &Session, p: &Value, cmd: &'static str) -> Result<String> {
    let path = str_p(p, "path").filter(|p| Path::new(p).is_absolute()).ok_or_else(|| bad(cmd, "choose an absolute folder path"))?;
    folder_path(s, path, cmd)
}

fn folder_path(s: &Session, path: &str, cmd: &'static str) -> Result<String> {
    crate::doc_path::resolve(path, s.path.as_deref().map(Path::new)).map_err(|e| bad(cmd, format!("cannot open linked folder: {e}")))
}

pub(super) fn link(s: &mut Session, p: &Value) -> Result<Value> {
    let target = bin(s, p, LINK)?;
    if target.linked_folder.is_some() {
        return Err(bad(LINK, "this bin already has a linked folder; use Relink Folder"));
    }
    sync(s, target.id, chosen_folder(s, p, LINK)?, true)
}

pub(super) fn refresh(s: &mut Session, p: &Value) -> Result<Value> {
    let target = bin(s, p, REFRESH)?;
    let root = target.linked_folder.as_deref().ok_or_else(|| bad(REFRESH, "this bin has no linked folder"))?;
    sync(s, target.id, folder_path(s, root, REFRESH)?, false)
}

struct Addition {
    name: String,
    label: Label,
    kind: ItemKind,
}

/// Group new files by subdirectory. An existing item anywhere in the project keeps its id,
/// edits and bin. An invalid media file is reported alongside files that could be opened.
fn discover(
    s: &Session,
    tree: &Folder,
    parents: &mut Vec<String>,
    known: &mut BTreeSet<String>,
    groups: &mut BTreeMap<Vec<String>, Vec<Addition>>,
    errors: &mut Vec<String>,
) {
    for path in &tree.files {
        if !filmcraft_media::is_importable(Path::new(path)) || !known.insert(path_key(path)) {
            continue;
        }
        let item = || -> Result<Addition> {
            let src = s.media.open_file(path, &*s.services)?;
            let identity = media_relink::identity_of(&*s.services, path).map_err(|e| bad(REFRESH, e.to_string()))?;
            let (label, kind) = file_item(&s.prefs, path, src.info().clone(), identity);
            Ok(Addition { name: base_name(path), label, kind })
        };
        match item() {
            Ok(item) => groups.entry(parents.clone()).or_default().push(item),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    for child in &tree.subs {
        parents.push(child.name.clone());
        discover(s, child, parents, known, groups, errors);
        parents.pop();
    }
}

fn sub_bin(project: &mut Project, mut id: BinId, components: &[String]) -> Result<BinId> {
    for name in components {
        let parent = project.root.find_bin(id).ok_or_else(|| bad(REFRESH, "bin no longer exists"))?;
        let mut matches = parent.children.iter().filter_map(|entry| match entry {
            BinEntry::Bin(child) if child.name == *name => Some(child),
            _ => None,
        });
        let first = matches.next();
        if matches.next().is_some() || first.is_some_and(|b| b.linked_folder.is_some()) {
            return Err(bad(REFRESH, format!("cannot choose a sub-bin for {name}; rename the conflicting bin")));
        }
        id = first.map(|b| b.id).unwrap_or_else(|| project.add_bin(name, Some(id)));
    }
    Ok(id)
}

fn scan(s: &Session, root: &str, cmd: &'static str) -> Result<Option<Folder>> {
    let mut errors = Vec::new();
    let mut budget = FOLDER_IMPORT_MAX_FOLDERS;
    let tree = walk_folder(&*s.services, root, 0, &mut budget, &mut errors, false);
    if !errors.is_empty() {
        return Err(bad(cmd, errors.join("; ")));
    }
    Ok(tree)
}

fn sync(s: &mut Session, id: BinId, root: String, linking: bool) -> Result<Value> {
    let tree = scan(s, &root, if linking { LINK } else { REFRESH })?;
    let mut errors = Vec::new();
    let mut known: BTreeSet<_> = s
        .project
        .items
        .values()
        .filter_map(|it| {
            let MediaRef::File { path } = &it.as_media()?.media else { return None };
            s.media.follow(path).ok().map(|p| path_key(&p))
        })
        .collect();
    let mut groups = BTreeMap::new();
    if let Some(tree) = &tree {
        discover(s, tree, &mut Vec::new(), &mut known, &mut groups, &mut errors);
    }
    let mut items = Vec::new();
    if linking || !groups.is_empty() {
        s.edit(if linking { "Link Folder" } else { "Refresh Folder" }, |pr, _| {
            if linking {
                pr.root.find_bin_mut(id).ok_or_else(|| bad(LINK, "bin no longer exists"))?.linked_folder = Some(root.clone());
            }
            for (parts, additions) in groups {
                let parent = sub_bin(pr, id, &parts)?;
                for add in additions {
                    items.push(pr.add_item(&add.name, add.label, add.kind, Some(parent)));
                }
            }
            Ok(())
        })?;
    }
    if errors.is_empty() {
        s.toast(format!("Linked folder: {} new media items", items.len()));
    } else {
        s.error_toast(REFRESH, format!("Linked folder: {} new items; {}", items.len(), errors.join("; ")));
    }
    Ok(json!({"bin": id, "path": root, "items": items, "errors": errors}))
}

pub(super) fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    let target = bin(s, p, RELINK)?;
    let id = target.id;
    let old = target.linked_folder.as_deref().ok_or_else(|| bad(RELINK, "this bin has no linked folder"))?;
    let old = folder_path(s, old, RELINK)?;
    let root = chosen_folder(s, p, RELINK)?;
    // Match against the actual directory listing, preserving relative names and excluding
    // aliases to files or trees outside the chosen folder.
    let mut candidates = BTreeSet::new();
    let mut directories = BTreeSet::new();
    let mut folders: Vec<_> = scan(s, &root, RELINK)?.into_iter().map(|f| (PathBuf::from(&root), f)).collect();
    while let Some((dir, folder)) = folders.pop() {
        candidates.extend(folder.files.into_iter().map(PathBuf::from));
        folders.extend(folder.subs.into_iter().map(|f| (dir.join(&f.name), f)));
        directories.insert(dir);
    }
    let mut links = Vec::new();
    let mut bins = vec![&s.project.root];
    while let Some(bin) = bins.pop() {
        bins.extend(bin.children.iter().filter_map(|e| if let BinEntry::Bin(b) = e { Some(b) } else { None }));
        if let Some(linked) = bin.linked_folder.as_deref()
            && let Ok(linked) = folder_path(s, linked, RELINK)
            && let Ok(relative) = Path::new(&linked).strip_prefix(&old)
        {
            let dir = Path::new(&root).join(relative);
            if !directories.contains(&dir) {
                return Err(bad(RELINK, format!("the new folder is missing linked directory {}", relative.display())));
            }
            links.push((bin.id, dir.to_string_lossy().into_owned()));
        }
    }
    // Project bins are an editorial organisation. An item already imported into a different
    // bin, or moved there later, still points into the same on-disk tree.
    let mut paths = BTreeMap::<PathBuf, Vec<ItemId>>::new();
    for it in s.project.items.values() {
        let Some(m) = it.as_media() else { continue };
        let MediaRef::File { path } = &m.media else { continue };
        if let Ok(path) = s.media.follow(path) {
            paths.entry(PathBuf::from(path_key(&path))).or_default().push(it.id);
        }
    }
    let mut plans = Vec::new();
    for (file, items) in &paths {
        let Ok(relative) = file.strip_prefix(&old) else { continue };
        let path = Path::new(&root).join(relative);
        if !candidates.contains(&path) {
            return Err(bad(RELINK, format!("expected media file {} was not found in the new folder", relative.display())));
        }
        if &path != file && paths.contains_key(&path) {
            return Err(bad(RELINK, format!("{} already belongs to another project item", path.display())));
        }
        let path = path.to_str().ok_or_else(|| bad(RELINK, "unrepresentable media path"))?;
        for &item in items {
            let Some(m) = s.project.item(item).and_then(|it| it.as_media()) else { continue };
            if m.info.kind == filmcraft_media::MediaKind::ImageSequence {
                return Err(bad(RELINK, "relink image sequences individually before moving this folder"));
            }
            // Same bytes are a stronger match than the nominal metadata, which may have been
            // interpreted in the project (for example the frame rate of a still).
            let options = media_relink::MatchOptions { metadata: m.identity.is_none(), duration: m.identity.is_none(), ..Default::default() };
            let mut cand = media_relink::check_candidate(s, item, path, &options)?;
            if !cand.ok {
                return Err(bad(RELINK, format!("{path}: {}", cand.problems.join(", "))));
            }
            // Identical bytes keep interpreted still timebases and every existing source property.
            // Reopen lazily after commit, so a large bin doesn't hold one reader per candidate.
            if cand.identity_match == Some(true) {
                cand.info = None;
            }
            cand.source = None;
            plans.push(media_relink::Plan { item, cand });
        }
    }
    s.edit_group("Relink Folder", |s| {
        let items = if plans.is_empty() { Vec::new() } else { media_relink::apply(s, plans, false, None, "Relink Folder")? };
        s.edit("Relink Folder", |pr, _| {
            for (id, dir) in links {
                pr.root.find_bin_mut(id).ok_or_else(|| bad(RELINK, "bin no longer exists"))?.linked_folder = Some(dir);
            }
            Ok(())
        })?;
        Ok(json!({"bin": id, "path": root, "items": items}))
    })
}
