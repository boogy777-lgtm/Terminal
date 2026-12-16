//! Portable presentation definitions for the immutable latest-daily demo.
//!
//! Settings are fixed by the definition, not supplied by a workspace.
//! Bindings select a canonical demo daily fixture; results are not retained in
//! workspace documents. Missing inputs yield no value, and immutable fixtures
//! do not become stale.

pub use terminal_ema_spread::latest as ema_spread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WidgetSpec {
    pub id: &'static str,
    pub renderer: &'static str,
    pub output: &'static str,
    pub title: &'static str,
    pub version: u16,
    pub overlays: &'static [i32],
    pub surfaces: &'static [&'static str],
    /// Minimum presentation size in logical units, not workspace geometry.
    pub min_width: u16,
    pub min_height: u16,
}

impl WidgetSpec {
    pub fn supports(&self, surface: &str) -> bool {
        self.surfaces.contains(&surface)
    }

    /// Workspace v1 carries no arbitrary settings.
    pub fn accepts(&self, renderer: &str, version: u16, output: &str, time_mode: &str) -> bool {
        self.renderer == renderer
            && self.version == version
            && self.output == output
            && time_mode == "latest"
    }
}

const BOTH: &[&str] = &["desktop.gpui", "android.compose"];

pub const FAST: WidgetSpec = WidgetSpec {
    id: "fast",
    renderer: "candles.fast",
    output: "ohlcv",
    title: "Быстрые EMA",
    version: 1,
    overlays: &[9, 21, 50],
    surfaces: BOTH,
    min_width: 320,
    min_height: 240,
};

pub const SLOW: WidgetSpec = WidgetSpec {
    id: "slow",
    renderer: "candles.slow",
    output: "ohlcv",
    title: "Длинные EMA",
    version: 1,
    overlays: &[100, 200],
    surfaces: BOTH,
    min_width: 320,
    min_height: 240,
};

pub const JOURNAL: WidgetSpec = WidgetSpec {
    id: "journal",
    renderer: "desktop.journal",
    output: "observations",
    title: "Журнал",
    version: 1,
    overlays: &[],
    surfaces: &["desktop.gpui"],
    min_width: 320,
    min_height: 160,
};

pub const SPREAD: WidgetSpec = WidgetSpec {
    id: "spread",
    renderer: "ema.spread",
    output: "spread",
    title: "Ширина EMA",
    version: 1,
    overlays: &terminal_ema_spread::PERIODS,
    surfaces: BOTH,
    min_width: 240,
    min_height: 21,
};

/// All definitions available for negotiation; instance IDs are independent.
pub const ALL: &[WidgetSpec] = &[FAST, SLOW, JOURNAL, SPREAD];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_are_unique_and_compatibility_is_exact() {
        for (index, spec) in ALL.iter().enumerate() {
            assert!(ALL[index + 1..]
                .iter()
                .all(|other| spec.id != other.id && spec.renderer != other.renderer));
            assert!(spec.accepts(spec.renderer, 1, spec.output, "latest"));
            assert!(!spec.accepts("other", 1, spec.output, "latest"));
            assert!(!spec.accepts(spec.renderer, 2, spec.output, "latest"));
            assert!(!spec.accepts(spec.renderer, 1, "other", "latest"));
            assert!(!spec.accepts(spec.renderer, 1, spec.output, "history"));
            assert!(spec.supports("desktop.gpui"));
            assert_eq!(spec.supports("android.compose"), spec != &JOURNAL);
            assert!(!spec.supports("unknown"));
            assert!(spec.min_width > 0 && spec.min_height > 0);
        }
    }
}
