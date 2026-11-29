/// Some local chat templates return a leading tagged block inside the answer instead of
/// a separate field. Interpret it only for display, never inside prose or a code example.
pub(super) fn assistant_parts<'a>(thinking: &'a str, content: &'a str, finished: bool) -> (&'a str, &'a str) {
    let leading = content.trim_start();
    if let Some(block) = leading.strip_prefix("<think>") {
        if let Some((thought, answer)) = block.split_once("</think>") {
            return (if thinking.is_empty() { thought.trim() } else { thinking }, answer.trim_start_matches(['\r', '\n']));
        }
        return (if thinking.is_empty() { block } else { thinking }, "");
    } else if !finished && !leading.is_empty() && "<think>".starts_with(leading) {
        return (thinking, "");
    }
    (thinking, content)
}
