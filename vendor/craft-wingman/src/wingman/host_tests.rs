use super::session::{mentions, sections};
use super::*;

#[test]
fn references_are_explicit_and_unique() {
    let choices = ["selection", "document"];
    let text = "Ask user@document.com about `@selection`, not @documentary. Compare @document with @selection and @document.";
    assert_eq!(mentions(text, &choices), ["document", "selection"]);
}
#[test]
fn inspection_cannot_reveal_write_only_sections() {
    let tools = [Tool::new("inspect", "", json!({}), false).section("Document"), Tool::new("rename", "", json!({}), true).section("Edit")];
    assert_eq!(sections(&tools, Mode::Read).into_iter().collect::<Vec<_>>(), ["Document"]);
    assert_eq!(sections(&tools, Mode::Edit).into_iter().collect::<Vec<_>>(), ["Document", "Edit"]);
    assert_eq!(sections(&tools, Mode::Mcp).into_iter().collect::<Vec<_>>(), ["Document", "Edit", "External tools"]);
}
#[test]
fn stopping_records_denied_calls_without_running_them() {
    let mut queue = VecDeque::new();
    let mut call = ToolCall::default();
    call.id = "pending".into();
    queue.push_back(call);
    let history = interrupted_history(
        vec![json!({"role":"user","content":"cut"}), json!({"role":"assistant","tool_calls":[{"id":"pending"}]})],
        None,
        queue,
        "Not applied.",
    )
    .unwrap();
    assert_eq!(history[2], json!({"role":"tool","tool_call_id":"pending","content":"Not applied."}));
}
