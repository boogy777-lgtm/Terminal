//! Portable logical workspace; native placement and data snapshots stay private.
use crate::{
    Symbol,
    model::{self, Pane},
    profile,
};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};
use terminal_application::snapshot::Binding;
use terminal_protocol::{
    MAX_RESPONSE, ProtocolError,
    workspace::{self as wire, Context, Widget, Workspace},
};
use terminal_runtime::widgets::{FAST, JOURNAL, SLOW, SPREAD, WidgetSpec};

const ID: &str = "desktop.demo";
const VERSION: u16 = 1;
const PRIMARY: &str = "primary";

trait DesktopWidget {
    fn widget(&self, symbol: Symbol, follows: bool) -> Widget;
    fn read(&self, widget: &Widget) -> Result<Symbol, ProtocolError>;
}

impl DesktopWidget for WidgetSpec {
    fn widget(&self, symbol: Symbol, follows: bool) -> Widget {
        Widget {
            id: self.id.into(),
            renderer: self.renderer.into(),
            renderer_version: self.version,
            group: follows.then(|| PRIMARY.into()),
            binding: context(symbol),
            output: self.output.into(),
            time_mode: "latest".into(),
        }
    }

    fn read(&self, widget: &Widget) -> Result<Symbol, ProtocolError> {
        if widget.renderer != self.renderer || widget.renderer_version != self.version {
            return Err(ProtocolError::Invalid("UNSUPPORTED_RENDERER"));
        }
        if !self.supports("desktop.gpui")
            || widget.id != self.id
            || !self.accepts(
                &widget.renderer,
                widget.renderer_version,
                &widget.output,
                &widget.time_mode,
            )
        {
            return Err(ProtocolError::Invalid("unsupported widget settings"));
        }
        symbol(&widget.binding)
    }
}

fn context(symbol: Symbol) -> Context {
    let Binding {
        namespace,
        instance,
        instrument,
        series,
        timeframe,
    } = symbol.binding();
    Context {
        namespace,
        instance,
        instrument,
        series,
        timeframe,
    }
}

fn symbol(context: &Context) -> Result<Symbol, ProtocolError> {
    let selected = Symbol::ALL
        .into_iter()
        .find(|symbol| symbol.ticker() == context.instrument)
        .ok_or(ProtocolError::Invalid("unsupported demo instrument"))?;
    let b = selected.binding();
    if context.namespace != b.namespace
        || context.instance != b.instance
        || context.series != b.series
        || context.timeframe != b.timeframe
    {
        return Err(ProtocolError::Invalid("unsupported demo binding"));
    }
    Ok(selected)
}

pub fn encode(profile: &model::Workspace) -> Result<Vec<u8>, ProtocolError> {
    if !profile.valid() {
        return Err(ProtocolError::Invalid("desktop profile"));
    }
    let tabs = profile
        .tabs()
        .iter()
        .map(|tab| {
            let primary = tab.symbol();
            let mut widgets = vec![
                FAST.widget(primary, true),
                SLOW.widget(tab.view(Pane::Slow).symbol, !tab.pinned()),
            ];
            if tab.events {
                widgets.push(JOURNAL.widget(primary, true));
            }
            if tab.spread {
                widgets.push(SPREAD.widget(primary, true));
            }
            wire::Tab {
                name: tab.name.clone(),
                widgets,
            }
        })
        .collect();
    wire::encode(&Workspace {
        version: VERSION,
        id: ID.into(),
        active: profile.active() as u32, // valid() already bounded this by MAX_TABS.
        tabs,
        watchlist: profile.watch().iter().copied().map(context).collect(),
    })
}

pub fn decode(bytes: &[u8]) -> Result<model::Workspace, ProtocolError> {
    let ws = wire::decode(bytes)?;
    if ws.version != VERSION || ws.id != ID {
        return Err(ProtocolError::Invalid("unsupported demo workspace"));
    }
    let tabs = ws
        .tabs
        .iter()
        .map(|tab| {
            let (fast, slow, journal, spread) = match &tab.widgets[..] {
                [fast, slow] => (fast, slow, None, None),
                [fast, slow, widget] if widget.id == JOURNAL.id => (fast, slow, Some(widget), None),
                [fast, slow, widget] if widget.id == SPREAD.id => (fast, slow, None, Some(widget)),
                [fast, slow, journal, spread] => (fast, slow, Some(journal), Some(spread)),
                _ => return Err(ProtocolError::Invalid("unsupported widgets in tab")),
            };
            let primary = FAST.read(fast)?;
            let secondary = SLOW.read(slow)?;
            if fast.group.as_deref() != Some(PRIMARY) {
                return Err(ProtocolError::Invalid("fast widget must follow primary"));
            }
            let pinned = match slow.group.as_deref() {
                None => Some(secondary),
                Some(PRIMARY) if secondary == primary => None,
                _ => return Err(ProtocolError::Invalid("inconsistent slow binding")),
            };
            if let Some(journal) = journal
                && (JOURNAL.read(journal)? != primary || journal.group.as_deref() != Some(PRIMARY))
            {
                return Err(ProtocolError::Invalid("inconsistent journal binding"));
            }
            if let Some(spread) = spread
                && (SPREAD.read(spread)? != primary || spread.group.as_deref() != Some(PRIMARY))
            {
                return Err(ProtocolError::Invalid("inconsistent spread binding"));
            }
            Ok(model::Tab::from_bindings(
                &tab.name,
                primary,
                pinned,
                journal.is_some(),
                spread.is_some(),
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let watch = ws
        .watchlist
        .iter()
        .map(symbol)
        .collect::<Result<Vec<_>, _>>()?;
    model::Workspace::from_bindings(tabs, ws.active as usize, watch).ok_or(ProtocolError::Invalid(
        "desktop tab or watchlist constraints",
    ))
}

type FileResult = Result<(), Box<dyn std::error::Error>>;

fn save_new(path: &Path, ws: &model::Workspace) -> FileResult {
    let bytes = encode(ws)?;
    let mut file = File::create_new(path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn export_profile(dir: &Path, path: &Path) -> FileResult {
    save_new(path, &profile::read(dir)?)
}

pub fn export_default(path: &Path) -> FileResult {
    save_new(path, &model::Workspace::default())
}

pub fn import_profile(dir: &Path, path: &Path) -> FileResult {
    let mut bytes = vec![];
    File::open(path)?
        .take(MAX_RESPONSE as u64 + 1)
        .read_to_end(&mut bytes)?;
    let workspace = decode(&bytes)?;
    profile::install(dir, &workspace)?;
    Ok(())
}
