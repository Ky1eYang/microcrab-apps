//! Persists desktop window geometry and three-column pane layout across restarts.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::State;

pub const DEFAULT_WIDTH: u32 = 1440;
pub const DEFAULT_HEIGHT: u32 = 900;
pub const MIN_WIDTH: u32 = 720;
pub const MIN_HEIGHT: u32 = 560;
pub const DEFAULT_SIDEBAR_WIDTH: u32 = 260;
pub const DEFAULT_INSPECTOR_WIDTH: u32 = 440;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowLayoutState {
    pub width: u32,
    pub height: u32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
    pub sidebar_width: u32,
    pub sidebar_collapsed: bool,
    pub inspector_width: u32,
    pub inspector_open: bool,
    pub inspector_tab: String,
}

impl Default for WindowLayoutState {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            x: None,
            y: None,
            maximized: false,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_collapsed: false,
            inspector_width: DEFAULT_INSPECTOR_WIDTH,
            inspector_open: false,
            inspector_tab: "changes".to_owned(),
        }
    }
}

impl WindowLayoutState {
    pub fn clamped(mut self) -> Self {
        self.width = self.width.clamp(MIN_WIDTH, 7680);
        self.height = self.height.clamp(MIN_HEIGHT, 4320);
        self.sidebar_width = self.sidebar_width.clamp(220, 360);
        self.inspector_width = self.inspector_width.clamp(360, 720);
        if !matches!(
            self.inspector_tab.as_str(),
            "changes" | "trace" | "artifacts" | "subagents" | "plugins"
        ) {
            self.inspector_tab = "changes".to_owned();
        }
        if let Some(x) = self.x {
            if !(-4000..=12000).contains(&x) {
                self.x = None;
            }
        }
        if let Some(y) = self.y {
            if !(-4000..=12000).contains(&y) {
                self.y = None;
            }
        }
        self
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneLayoutPatch {
    pub sidebar_width: Option<u32>,
    pub sidebar_collapsed: Option<bool>,
    pub inspector_width: Option<u32>,
    pub inspector_open: Option<bool>,
    pub inspector_tab: Option<String>,
}

#[derive(Default)]
pub struct WindowStateStore {
    inner: Mutex<StoreInner>,
}

#[derive(Default)]
struct StoreInner {
    path: Option<PathBuf>,
    state: WindowLayoutState,
}

impl WindowStateStore {
    pub fn init(&self, path: PathBuf) -> WindowLayoutState {
        let loaded = load_from_path(&path).unwrap_or_default().clamped();
        let mut g = self.inner.lock().unwrap();
        g.path = Some(path);
        g.state = loaded.clone();
        loaded
    }

    pub fn get(&self) -> WindowLayoutState {
        self.inner.lock().unwrap().state.clone()
    }

    pub fn update_geometry(
        &self,
        width: Option<u32>,
        height: Option<u32>,
        x: Option<i32>,
        y: Option<i32>,
        maximized: Option<bool>,
    ) {
        let (path, snapshot) = {
            let mut g = self.inner.lock().unwrap();
            if let Some(m) = maximized {
                g.state.maximized = m;
            }
            if !g.state.maximized {
                if let Some(w) = width {
                    if w >= MIN_WIDTH {
                        g.state.width = w;
                    }
                }
                if let Some(h) = height {
                    if h >= MIN_HEIGHT {
                        g.state.height = h;
                    }
                }
                if x.is_some() {
                    g.state.x = x;
                }
                if y.is_some() {
                    g.state.y = y;
                }
            }
            g.state = g.state.clone().clamped();
            (g.path.clone(), g.state.clone())
        };
        if let Some(p) = path {
            let _ = save_to_path(&p, &snapshot);
        }
    }

    pub fn patch_panes(&self, patch: PaneLayoutPatch) -> Result<WindowLayoutState, String> {
        let (path, snapshot) = {
            let mut g = self.inner.lock().unwrap();
            if let Some(v) = patch.sidebar_width {
                g.state.sidebar_width = v;
            }
            if let Some(v) = patch.sidebar_collapsed {
                g.state.sidebar_collapsed = v;
            }
            if let Some(v) = patch.inspector_width {
                g.state.inspector_width = v;
            }
            if let Some(v) = patch.inspector_open {
                g.state.inspector_open = v;
            }
            if let Some(v) = patch.inspector_tab {
                g.state.inspector_tab = v;
            }
            g.state = g.state.clone().clamped();
            (g.path.clone(), g.state.clone())
        };
        if let Some(p) = path {
            save_to_path(&p, &snapshot)?;
        }
        Ok(snapshot)
    }
}

fn load_from_path(path: &Path) -> Option<WindowLayoutState> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_to_path(path: &Path, state: &WindowLayoutState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let data = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn desktop_get_layout_state(store: State<'_, WindowStateStore>) -> WindowLayoutState {
    store.get()
}

#[tauri::command]
pub fn desktop_save_layout_state(
    store: State<'_, WindowStateStore>,
    patch: PaneLayoutPatch,
) -> Result<WindowLayoutState, String> {
    store.patch_panes(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_state_clamps_and_roundtrips_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("window-state.json");

        let store = WindowStateStore::default();
        let initial = store.init(file.clone());
        assert_eq!(initial.width, DEFAULT_WIDTH);
        assert_eq!(initial.sidebar_width, DEFAULT_SIDEBAR_WIDTH);

        store.update_geometry(Some(1280), Some(800), Some(120), Some(64), Some(false));
        let patched = store
            .patch_panes(PaneLayoutPatch {
                sidebar_width: Some(999),
                sidebar_collapsed: Some(true),
                inspector_width: Some(100),
                inspector_open: Some(true),
                inspector_tab: Some("invalid".into()),
            })
            .unwrap();
        assert_eq!(patched.sidebar_width, 360);
        assert_eq!(patched.inspector_width, 360);
        assert_eq!(patched.inspector_tab, "changes");
        assert!(patched.sidebar_collapsed);
        assert!(patched.inspector_open);

        let reloaded_store = WindowStateStore::default();
        let reloaded = reloaded_store.init(file);
        assert_eq!(reloaded.width, 1280);
        assert_eq!(reloaded.height, 800);
        assert_eq!(reloaded.x, Some(120));
        assert_eq!(reloaded.y, Some(64));
        assert_eq!(reloaded.sidebar_width, 360);
        assert!(reloaded.inspector_open);
    }
}
