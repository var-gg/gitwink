//! The panel stays mounted while hidden. A show request is not evidence
//! that anyone saw a hint. Only a visible webview can accept its own token.
mod launch;

use serde::Serialize;
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::{settings, window};
use launch::Intent;
pub(crate) use launch::{observe, restart_env};

#[derive(Default)]
pub(crate) struct Introduction(Mutex<Session>);

#[derive(Default)]
struct Session {
    pending: bool,
    ready: bool,
    // Also fences a control or explicit summon before the ready handshake.
    revision: u64,
    token: Option<u64>,
    shortcut: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IntroFrame {
    revision: u64,
    token: Option<u64>,
    pending: bool,
    shortcut: Option<String>,
}

impl Introduction {
    fn lock(&self) -> MutexGuard<'_, Session> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Session {
    fn ready(&mut self, intent: Intent, foreground: impl FnOnce() -> bool) -> bool {
        let cold = !std::mem::replace(&mut self.ready, true) && self.revision == 0;
        cold && match intent {
            Intent::Explicit => true,
            Intent::Ordinary => self.pending && foreground(),
            Intent::Quiet => false,
        }
    }

    fn interrupt(&mut self) -> u64 {
        self.revision += 1;
        self.token = None;
        self.revision
    }

    fn shown(&mut self, ticket: u64, visible: bool) -> bool {
        if !visible || !self.pending || self.revision != ticket {
            return false;
        }
        self.revision += 1;
        self.token = Some(self.revision);
        true
    }

    fn frame(&self) -> IntroFrame {
        IntroFrame {
            revision: self.revision,
            token: self.token,
            pending: self.pending,
            shortcut: self.shortcut.clone(),
        }
    }

    fn accept(
        &mut self,
        token: u64,
        visible: bool,
        write: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if !visible || !self.pending || self.token != Some(token) {
            return Ok(false);
        }
        write()?;
        self.pending = false;
        // The already-painted line remains until dismissal or hide.
        Ok(true)
    }
}

pub(crate) fn prepare(app: &AppHandle) {
    let pending = settings::prepare_panel_intro(app).unwrap_or_else(|error| {
        eprintln!("gitwink: unable to determine first run ({error:#})");
        false
    });
    app.state::<Introduction>().lock().pending = pending;
}

pub(crate) fn should_summon_again(args: &[String]) -> bool {
    launch::intent(args) != Intent::Quiet
}

fn publish(app: &AppHandle, frame: IntroFrame) {
    let _ = app.emit_to("panel", "panel://introduction", frame);
}

pub(crate) fn registered(app: &AppHandle) -> Option<String> {
    app.state::<Introduction>().lock().shortcut.clone()
}

pub(crate) fn set_shortcut(app: &AppHandle, shortcut: Option<String>) {
    let state = app.state::<Introduction>();
    let mut session = state.lock();
    session.shortcut = shortcut;
    if session.token.is_some() {
        session.revision += 1;
        let frame = session.frame();
        drop(session);
        publish(app, frame);
    }
}

/// Hide, a new summon and targeted activations all cancel the previous
/// token. Never hold this lock during native show, focus or event emission.
pub(crate) fn interrupt(app: &AppHandle) -> u64 {
    let state = app.state::<Introduction>();
    let mut session = state.lock();
    let clear = session.token.is_some();
    let revision = session.interrupt();
    if clear {
        let frame = session.frame();
        drop(session);
        publish(app, frame);
    }
    revision
}

pub(crate) fn summoned(app: &AppHandle, ticket: u64, visible: bool) {
    let state = app.state::<Introduction>();
    let mut session = state.lock();
    if session.shown(ticket, visible) && session.ready {
        let frame = session.frame();
        drop(session);
        publish(app, frame);
    }
}

#[tauri::command]
pub(crate) fn panel_ready(window: WebviewWindow) -> Result<IntroFrame, String> {
    if window.label() != "panel" {
        return Err("panel only".into());
    }
    let app = window.app_handle();
    // The profile may have been briefly locked at startup. Retry at this
    // handshake, even when a control/background start remains quiet.
    settings::retry_panel_intro_seed(app);
    let state = app.state::<Introduction>();
    let args = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let show = state
        .lock()
        .ready(launch::intent(&args), launch::foreground);
    if show {
        window::summon_panel(app);
    }
    // Listener attached first, snapshot second. Revision ordering covers
    // both a lost early event and an older response racing a new target.
    let frame = state.lock().frame();
    Ok(frame)
}

#[tauri::command]
pub(crate) fn acknowledge_panel_intro(window: WebviewWindow, token: u64) -> Result<bool, String> {
    if window.label() != "panel" {
        return Err("panel only".into());
    }
    let visible = window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true);
    let app = window.app_handle();
    let state = app.state::<Introduction>();
    let result = state
        .lock()
        .accept(token, visible, || settings::acknowledge_panel_intro(app));
    result.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests;
