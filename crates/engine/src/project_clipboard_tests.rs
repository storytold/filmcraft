//! Copy, Cut and Paste in the Project panel. Copy duplicates the items into a bin, Cut marks them
//! so Paste moves them there instead, and one Undo takes the move back.

use serde_json::json;

use crate::Session;

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn first_media(s: &Session) -> filmcraft_project::ItemId {
    s.project.items.values().find(|i| matches!(i.kind, filmcraft_project::ItemKind::Media(_))).map(|i| i.id).expect("the demo project holds media")
}

fn new_bin(s: &mut Session, name: &str) -> filmcraft_project::BinId {
    let reply = s.execute("file.newBin", json!({"name": name})).unwrap();
    filmcraft_project::BinId(reply["bin"].as_u64().unwrap())
}

#[test]
fn copy_and_paste_duplicates_the_items_into_the_named_bin() {
    let mut s = demo();
    let id = first_media(&s);
    let from = s.project.root.parent_of(id).unwrap();
    let bin = new_bin(&mut s, "Selects");
    let copied = s.execute("project.copy", json!({"items": [id.0]})).unwrap();
    assert_eq!(copied["copied"], json!(1));
    let pasted = s.execute("project.paste", json!({"bin": bin.0})).unwrap();
    let copy = filmcraft_project::ItemId(pasted["items"][0].as_u64().unwrap());
    assert_eq!(s.project.root.parent_of(copy), Some(bin), "the copy lands in the bin Paste names");
    assert_eq!(s.project.root.parent_of(id), Some(from), "Copy leaves the original where it was");
    assert_eq!(s.project.item(copy).unwrap().name, s.project.item(id).unwrap().name);
}

#[test]
fn cut_and_paste_moves_the_items_and_undo_puts_them_back() {
    let mut s = demo();
    let id = first_media(&s);
    let from = s.project.root.parent_of(id).unwrap();
    let bin = new_bin(&mut s, "Selects");
    let cut = s.execute("project.cut", json!({"items": [id.0]})).unwrap();
    assert_eq!(cut["cut"], json!(1));
    let pasted = s.execute("project.paste", json!({"bin": bin.0})).unwrap();
    assert_eq!(pasted["moved"], json!(1), "one item moved");
    assert_eq!(s.project.root.parent_of(id), Some(bin), "Cut then Paste moves the item");
    assert_eq!(s.state.project_selection, vec![id], "the pasted items are the selection");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.root.parent_of(id), Some(from), "one Undo takes the move back");
}

#[test]
fn paste_without_a_bin_puts_the_items_back_where_they_came_from() {
    let mut s = demo();
    let id = first_media(&s);
    let from = s.project.root.parent_of(id).unwrap();
    s.execute("project.copy", json!({"items": [id.0]})).unwrap();
    s.execute("project.paste", json!({})).unwrap();
    let copies: Vec<_> = s.project.items.values().filter(|i| i.name == s.project.item(id).unwrap().name && i.id != id).collect();
    assert_eq!(copies.len(), 1, "a second item with that name");
    assert_eq!(s.project.root.parent_of(copies[0].id), Some(from));
}

#[test]
fn paste_is_refused_until_something_is_copied() {
    let mut s = demo();
    let err = s.execute("project.paste", json!({})).unwrap_err();
    assert!(err.to_string().contains("copy or cut"), "{err}");
}
