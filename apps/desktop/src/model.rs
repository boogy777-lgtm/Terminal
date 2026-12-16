use crate::{BARS, Symbol};
use serde::{Deserialize, Serialize};
use std::ops::Range;

pub const MAX_TABS: usize = 12;
pub const MIN_SPAN: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Fast,
    Slow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub symbol: Symbol,
    first: usize,
    count: usize,
    #[serde(skip)]
    pub cursor: Option<usize>,
}

impl View {
    fn new(symbol: Symbol) -> Self {
        Self {
            symbol,
            first: BARS - 72,
            count: 72,
            cursor: None,
        }
    }

    fn valid(self) -> bool {
        (MIN_SPAN..=BARS).contains(&self.count) && self.first <= BARS - self.count
    }

    pub fn range(self) -> Range<usize> {
        self.first..self.first + self.count
    }

    pub fn index(self, fraction: f32) -> usize {
        self.first + Self::slot(self.count, fraction)
    }

    fn slot(count: usize, fraction: f32) -> usize {
        ((fraction.clamp(0., 1.) * count as f32) as usize).min(count - 1)
    }

    pub fn zoom(&mut self, inward: bool, anchor: f32) {
        let index = self.index(anchor);
        let step = self.count.div_ceil(6);
        let count = if inward {
            self.count - step
        } else {
            self.count + step
        };
        self.count = count.clamp(MIN_SPAN, BARS);
        self.first = index
            .saturating_sub(Self::slot(self.count, anchor))
            .min(BARS - self.count);
        self.cursor = Some(self.index(anchor));
    }

    pub fn pan_from(&mut self, initial: Self, delta: f32) {
        let steps = (-delta * initial.count as f32).round() as isize;
        self.first = initial
            .first
            .saturating_add_signed(steps)
            .min(BARS - self.count);
        self.cursor = None;
    }

    pub fn latest(&mut self, count: usize) {
        self.count = count.clamp(MIN_SPAN, BARS);
        self.first = BARS - self.count;
        self.cursor = None;
    }

    pub fn reveal(&mut self, index: usize) {
        let index = index.min(BARS - 1);
        self.first = index.saturating_sub(self.count / 2).min(BARS - self.count);
        self.cursor = Some(index);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    pub name: String,
    linked: View,
    pinned: Option<View>,
    pub columns: bool,
    pub ema: bool,
    pub volume: bool,
    pub grid: bool,
    pub events: bool,
    #[serde(default)]
    pub spread: bool,
}

impl Tab {
    fn new(name: &str, symbol: Symbol) -> Self {
        Self {
            name: name.into(),
            linked: View::new(symbol),
            pinned: None,
            columns: false,
            ema: true,
            volume: true,
            grid: true,
            events: true,
            spread: false,
        }
    }

    pub(crate) fn from_bindings(
        name: &str,
        primary: Symbol,
        pinned: Option<Symbol>,
        events: bool,
        spread: bool,
    ) -> Self {
        let mut tab = Self::new(name, primary);
        tab.pinned = pinned.map(View::new);
        tab.columns = pinned.is_some();
        tab.events = events;
        tab.spread = spread;
        tab
    }

    pub fn view(&self, pane: Pane) -> View {
        match pane {
            Pane::Fast => self.linked,
            Pane::Slow => self.pinned.unwrap_or(self.linked),
        }
    }

    pub fn view_mut(&mut self, pane: Pane) -> &mut View {
        match pane {
            Pane::Fast => &mut self.linked,
            Pane::Slow => self.pinned.as_mut().unwrap_or(&mut self.linked),
        }
    }

    pub fn pinned(&self) -> bool {
        self.pinned.is_some()
    }

    pub fn toggle_pin(&mut self) {
        self.pinned = if self.pinned() {
            None
        } else {
            Some(View {
                cursor: None,
                ..self.linked
            })
        };
    }

    pub fn symbol(&self) -> Symbol {
        self.linked.symbol
    }

    pub fn select(&mut self, symbol: Symbol) {
        if self.linked.symbol != symbol {
            self.linked.symbol = symbol;
            self.linked.cursor = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    version: u8,
    tabs: Vec<Tab>,
    active: usize,
    watch: Vec<Symbol>,
}

impl Default for Workspace {
    fn default() -> Self {
        let mut overview = Tab::new("Обзор", Symbol::Sber);
        overview.spread = true;
        Self {
            version: 1,
            tabs: vec![
                overview,
                Tab::from_bindings("Сравнение", Symbol::Sber, Some(Symbol::Gazp), true, false),
            ],
            active: 0,
            watch: Symbol::ALL.to_vec(),
        }
    }
}

pub fn valid_name(name: &str) -> bool {
    name.chars().nth(24).is_none() && !name.trim().is_empty() && !name.contains(char::is_control)
}

impl Workspace {
    pub(crate) fn from_bindings(tabs: Vec<Tab>, active: usize, watch: Vec<Symbol>) -> Option<Self> {
        let ws = Self {
            version: 1,
            tabs,
            active,
            watch,
        };
        ws.valid().then_some(ws)
    }

    pub(crate) fn valid(&self) -> bool {
        self.version == 1
            && self.tabs.len() <= MAX_TABS
            && self.active < self.tabs.len()
            && self.watch.len() <= Symbol::ALL.len()
            && self
                .watch
                .iter()
                .enumerate()
                .all(|(i, s)| !self.watch[..i].contains(s))
            && self.tabs.iter().all(|tab| {
                valid_name(&tab.name)
                    && self.watch.contains(&tab.symbol())
                    && tab.linked.valid()
                    && tab.pinned.is_none_or(View::valid)
            })
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn active(&self) -> usize {
        self.active
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    pub fn watch(&self) -> &[Symbol] {
        &self.watch
    }

    pub fn activate(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
        }
    }

    pub fn add(&mut self, duplicate: bool) {
        if self.tabs.len() == MAX_TABS {
            return;
        }
        let mut tab = if duplicate {
            self.tab().clone()
        } else {
            Tab::new("", self.tab().symbol())
        };
        let prefix = if duplicate {
            "Копия"
        } else {
            "Вкладка"
        };
        tab.name = format!("{prefix} {}", self.tabs.len() + 1);
        self.active += 1;
        self.tabs.insert(self.active, tab);
    }

    pub fn rename(&mut self, name: &str) -> bool {
        if !valid_name(name) {
            return false;
        }
        self.tab_mut().name = name.trim().into();
        true
    }

    pub fn move_tab(&mut self, direction: isize) {
        let to = self
            .active
            .saturating_add_signed(direction)
            .min(self.tabs.len() - 1);
        self.tabs.swap(self.active, to);
        self.active = to;
    }

    pub fn close(&mut self) {
        if self.tabs.len() > 1 {
            self.tabs.remove(self.active);
            self.active = self.active.min(self.tabs.len() - 1);
        }
    }

    pub fn toggle_symbol(&mut self, symbol: Symbol) {
        if let Some(ix) = self.watch.iter().position(|&s| s == symbol) {
            if self.watch.len() == 1 {
                return;
            }
            self.watch.remove(ix);
            for tab in &mut self.tabs {
                if tab.symbol() == symbol {
                    tab.select(self.watch[0]);
                }
            }
        } else {
            self.watch.push(symbol);
        }
    }
}
