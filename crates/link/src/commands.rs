//! Hands the Craft Link runners to the engine's command table.
//!
//! The engine holds four static rows: `link.editIn` (Clip menu, `Cmd+Alt+Shift+E`), `link.unlink`
//! (Clip menu), and `link.focus` and `link.refresh`, the wire methods of the peer. Each runs what
//! [`install`] gave it.
//!
//! `install` also sets the export hook ([`crate::stale::check_export`]): `file.exportMedia` refuses a
//! linked clip whose EffectCraft result is older than its comp.

use filmcraft_engine::link_commands::{Runners, set_runners};
use filmcraft_engine::{EngineError, Session};
use serde_json::Value;

use crate::edit_in::{EditInError, EditInOptions, edit_in, edit_in_enabled, require_saved};
use crate::host::{Host, host};
use crate::link_ops;
use crate::notice;
use crate::peer::{PeerChoice, SocketPeer};
use crate::prompt;

/// Point the engine's Craft Link rows at this crate. Call once per process before the first menu
/// is built.
pub fn install() {
    // The first call wins. A second install in one process keeps the first set, which is the same functions.
    let _ = set_runners(Runners { edit_in: run_installed, focus: link_ops::focus, unlink: link_ops::unlink, refresh: link_ops::refresh });
    let _ = filmcraft_engine::export_tools::set_link_export_check(crate::stale::check_export);
}

fn run_installed(session: &mut Session, params: &Value) -> filmcraft_engine::Result<Value> {
    // A new attempt answers the old question, whatever it was.
    prompt::take();
    // A new hand-off keeps the old one: the old banner is answered by moving on.
    notice::take();
    let reply = run_edit_in(session, params, &host()).map_err(|err| {
        if let Some(question) = err.prompt() {
            prompt::set(question);
        }
        EngineError::Other(err.to_string())
    })?;
    if let Some(pending) = notice::LinkNotice::from_reply(&reply) {
        notice::set(pending);
    }
    Ok(reply)
}

/// `link.editIn` on `host`: check, find or start EffectCraft, then [`edit_in`].
///
/// EffectCraft is reached before the project is touched, so a missing install, an unsupported
/// protocol, or an unanswered choice leaves the project exactly as it was.
pub fn run_edit_in(session: &mut Session, params: &Value, host: &Host) -> Result<Value, EditInError> {
    let opts = EditInOptions::from_params(params)?;
    require_saved(session).map_err(EditInError::Refused)?;
    edit_in_enabled(session).map_err(EditInError::Refused)?;
    // A clip that plays a linked result reopens that link, so prefer the window that holds it.
    let linked = crate::reopen::linked_selection(session).map_err(EditInError::Refused)?;
    let holds_project = linked.as_ref().map(|linked| linked.record.target_project.as_str());
    let mut peer = SocketPeer::connect(host, &PeerChoice { instance: opts.instance.as_deref(), holds_project }, opts.wait).map_err(|err| match err {
        // The dialog re-runs the command with the parameters it was given.
        EditInError::Starting(_) => EditInError::Starting(params.clone()),
        other => other,
    })?;
    edit_in(session, &mut peer, &*host.backend, &opts).map_err(|err| match err {
        // Same: the dialog runs the call again when the render of the missing sources ends.
        EditInError::Preparing(_) => EditInError::Preparing(params.clone()),
        other => other,
    })
}
