//! Portable workspace definitions. Renderer negotiation and platform geometry
//! are adapter concerns; this codec never drops an unknown renderer's binding.

use crate::{ProtocolError, MAX_RESPONSE};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

const VERSION: u16 = 1;
const MAX_TABS: usize = 12;
const MAX_TAB_NAME: usize = 24;
const MAX_WIDGETS: usize = 16;
const MAX_WATCHLIST: usize = 64;
// Same UTF-8 limit and text rules as v1 snapshot binding components.
const MAX_CONTEXT_PART_BYTES: usize = 1024;
use ProtocolError::Invalid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub version: u16,
    pub id: String,
    /// Zero-based index into `tabs`.
    pub active: u32,
    pub tabs: Vec<Tab>,
    pub watchlist: Vec<Context>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    pub name: String,
    pub widgets: Vec<Widget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Widget {
    pub id: String,
    pub renderer: String,
    pub renderer_version: u16,
    /// `None` pins a binding; a group follows one binding within this tab.
    pub group: Option<String>,
    pub binding: Context,
    pub output: String,
    pub time_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub namespace: String,
    pub instance: String,
    pub instrument: String,
    pub series: String,
    pub timeframe: String,
}

pub fn encode(workspace: &Workspace) -> Result<Vec<u8>, ProtocolError> {
    validate(workspace)?;
    let mut bytes = WorkspaceBytes(Vec::new());
    serde_json::to_writer(&mut bytes, workspace).map_err(|error| {
        if error.io_error_kind() == Some(io::ErrorKind::WriteZero) {
            ProtocolError::TooLarge
        } else {
            Invalid("workspace serialization")
        }
    })?;
    Ok(bytes.0)
}

pub fn decode(bytes: &[u8]) -> Result<Workspace, ProtocolError> {
    if bytes.len() > MAX_RESPONSE {
        return Err(ProtocolError::TooLarge);
    }
    let workspace = serde_json::from_slice(bytes).map_err(|_| Invalid("workspace schema"))?;
    validate(&workspace)?;
    Ok(workspace)
}

fn validate(workspace: &Workspace) -> Result<(), ProtocolError> {
    if workspace.version != VERSION {
        return Err(ProtocolError::Version);
    }
    if !identifier(&workspace.id) {
        return Err(Invalid("workspace id"));
    }
    if !(1..=MAX_TABS).contains(&workspace.tabs.len())
        || workspace.active >= workspace.tabs.len() as u32
    {
        return Err(Invalid("workspace tabs or active index"));
    }
    if !(1..=MAX_WATCHLIST).contains(&workspace.watchlist.len()) {
        return Err(Invalid("workspace watchlist size"));
    }
    let mut watchlist = HashSet::with_capacity(workspace.watchlist.len());
    for binding in &workspace.watchlist {
        validate_context(binding)?;
        if !watchlist.insert(binding) {
            return Err(Invalid("duplicate workspace watchlist binding"));
        }
    }
    for tab in &workspace.tabs {
        if !text(&tab.name) || tab.name.chars().count() > MAX_TAB_NAME {
            return Err(Invalid("workspace tab name"));
        }
        if !(1..=MAX_WIDGETS).contains(&tab.widgets.len()) {
            return Err(Invalid("workspace widget count"));
        }
        let mut ids = HashSet::with_capacity(tab.widgets.len());
        let mut groups = HashMap::new();
        for widget in &tab.widgets {
            if [
                &widget.id,
                &widget.renderer,
                &widget.output,
                &widget.time_mode,
            ]
            .into_iter()
            .any(|value| !identifier(value))
                || widget
                    .group
                    .as_deref()
                    .is_some_and(|group| !identifier(group))
                || widget.renderer_version == 0
            {
                return Err(Invalid("workspace widget identifier or renderer version"));
            }
            if !ids.insert(widget.id.as_str()) {
                return Err(Invalid("duplicate workspace widget id in tab"));
            }
            validate_context(&widget.binding)?;
            if let Some(group) = widget.group.as_deref() {
                if *groups.entry(group).or_insert(&widget.binding) != &widget.binding {
                    return Err(Invalid("inconsistent workspace group binding in tab"));
                }
            }
        }
    }
    Ok(())
}

fn validate_context(binding: &Context) -> Result<(), ProtocolError> {
    for part in [
        &binding.namespace,
        &binding.instance,
        &binding.instrument,
        &binding.series,
        &binding.timeframe,
    ] {
        if part.len() > MAX_CONTEXT_PART_BYTES || !text(part) {
            return Err(Invalid("workspace context"));
        }
    }
    Ok(())
}

fn text(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':'))
}

// Bound serialization itself, rather than allocate arbitrarily large bytes
// for an in-memory Workspace and throw the result away after writing.
struct WorkspaceBytes(Vec<u8>);

impl Write for WorkspaceBytes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > MAX_RESPONSE - self.0.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
