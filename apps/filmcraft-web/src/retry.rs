//! When an import runs again because the browser was still loading a file's bytes
//! ([`crate::import`]), testable without a browser: `tests/it/retry.rs` runs it natively.

/// Whether to import a path again, given how many `errors` and `items` the import reported and
/// whether a read was put off (`pending`). An import that brought its item in is done, whatever it
/// has to say besides: another one would add the item a second time.
pub fn import_again(errors: usize, items: usize, pending: bool) -> bool {
    pending && errors > 0 && items == 0
}
