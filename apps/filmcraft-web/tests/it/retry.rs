//! A browser import waits for bytes still loading, but never brings an item in twice. Runs natively.

#[path = "../../src/retry.rs"]
mod rules;

use rules::import_again;

#[test]
fn an_import_runs_again_only_while_its_bytes_load_and_nothing_came_in() {
    assert!(import_again(1, 0, true), "the file could not be read yet");
    assert!(!import_again(1, 1, true), "the item is in: its message is no reason to add it again");
    assert!(!import_again(0, 1, true), "a clean import");
    assert!(!import_again(1, 0, false), "nothing is loading: the error stands");
}
