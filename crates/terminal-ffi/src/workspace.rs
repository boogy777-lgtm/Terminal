use crate::{BarV2, SnapshotBindingV1};
use std::fmt;
use terminal_application::fixture;
use terminal_protocol::{
    workspace::{self as wire, Context, Tab, Widget, Workspace},
    ProtocolError,
};
use terminal_runtime::widgets;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceV1 {
    pub version: u16,
    pub id: String,
    pub active: u32,
    pub tabs: Vec<WorkspaceTabV1>,
    pub watchlist: Vec<SnapshotBindingV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceTabV1 {
    pub name: String,
    pub widgets: Vec<WorkspaceWidgetV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceWidgetV1 {
    pub id: String,
    pub renderer: String,
    pub renderer_version: u16,
    pub group: Option<String>,
    pub binding: SnapshotBindingV1,
    pub output: String,
    pub time_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspacePresentationV1 {
    pub title: String,
    pub overlays: Vec<i32>,
    pub spread: bool,
    pub min_width: u16,
    pub min_height: u16,
}

/// Negotiate an Android presentation without modifying the portable document.
#[uniffi::export]
pub fn workspace_widget_v1(widget: WorkspaceWidgetV1) -> Option<WorkspacePresentationV1> {
    let spec = widgets::ALL.iter().find(|spec| {
        spec.supports("android.compose")
            && spec.accepts(
                &widget.renderer,
                widget.renderer_version,
                &widget.output,
                &widget.time_mode,
            )
    })?;
    Some(WorkspacePresentationV1 {
        title: spec.title.into(),
        overlays: spec.overlays.to_vec(),
        spread: spec.renderer == widgets::SPREAD.renderer,
        min_width: spec.min_width,
        min_height: spec.min_height,
    })
}

#[uniffi::export]
pub fn workspace_spread_v1(periods: Vec<i32>, ema: Vec<Option<f64>>) -> Option<f64> {
    widgets::ema_spread(&periods, &ema)
}

#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum WorkspaceV1Error {
    UnsupportedVersion,
    Invalid { field: String },
    TooLarge,
    UnsupportedDemoBinding,
}

impl fmt::Display for WorkspaceV1Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, out)
    }
}

impl std::error::Error for WorkspaceV1Error {}

impl From<ProtocolError> for WorkspaceV1Error {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::Version => Self::UnsupportedVersion,
            ProtocolError::Invalid(field) => Self::Invalid {
                field: field.into(),
            },
            ProtocolError::TooLarge => Self::TooLarge,
        }
    }
}

/// Renderer IDs and data bindings are portable metadata, not permission to open a provider.
#[uniffi::export]
pub fn decode_workspace_v1(bytes: Vec<u8>) -> Result<WorkspaceV1, WorkspaceV1Error> {
    Ok(wire::decode(&bytes)?.into())
}

#[uniffi::export]
pub fn encode_workspace_v1(workspace: WorkspaceV1) -> Result<Vec<u8>, WorkspaceV1Error> {
    Ok(wire::encode(&workspace.into())?)
}

/// Resolve only the desktop's immutable daily synthetic fixture. No provider
/// configuration, runtime ownership, or credentials are taken from the binding.
#[uniffi::export]
pub fn workspace_demo_bars_v1(binding: SnapshotBindingV1) -> Result<Vec<BarV2>, WorkspaceV1Error> {
    use WorkspaceV1Error::UnsupportedDemoBinding;
    if binding.namespace != "demo"
        || binding.timeframe != "d1"
        || binding.instance.trim().is_empty()
        || binding.instrument.trim().is_empty()
    {
        return Err(UnsupportedDemoBinding);
    }
    let text = binding
        .series
        .strip_prefix("fixture.daily.v1:")
        .filter(|text| text.len() <= 10)
        .ok_or(UnsupportedDemoBinding)?;
    let seed: u32 = text.parse().map_err(|_| UnsupportedDemoBinding)?;
    if seed.to_string() != text {
        return Err(UnsupportedDemoBinding);
    }
    Ok(fixture::daily(seed, 260)
        .into_iter()
        .map(BarV2::from)
        .collect())
}

impl From<Workspace> for WorkspaceV1 {
    fn from(workspace: Workspace) -> Self {
        Self {
            version: workspace.version,
            id: workspace.id,
            active: workspace.active,
            tabs: workspace.tabs.into_iter().map(Into::into).collect(),
            watchlist: workspace.watchlist.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<WorkspaceV1> for Workspace {
    fn from(workspace: WorkspaceV1) -> Self {
        Self {
            version: workspace.version,
            id: workspace.id,
            active: workspace.active,
            tabs: workspace.tabs.into_iter().map(Into::into).collect(),
            watchlist: workspace.watchlist.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<Tab> for WorkspaceTabV1 {
    fn from(tab: Tab) -> Self {
        Self {
            name: tab.name,
            widgets: tab.widgets.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<WorkspaceTabV1> for Tab {
    fn from(tab: WorkspaceTabV1) -> Self {
        Self {
            name: tab.name,
            widgets: tab.widgets.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<Widget> for WorkspaceWidgetV1 {
    fn from(widget: Widget) -> Self {
        Self {
            id: widget.id,
            renderer: widget.renderer,
            renderer_version: widget.renderer_version,
            group: widget.group,
            binding: widget.binding.into(),
            output: widget.output,
            time_mode: widget.time_mode,
        }
    }
}

impl From<WorkspaceWidgetV1> for Widget {
    fn from(widget: WorkspaceWidgetV1) -> Self {
        Self {
            id: widget.id,
            renderer: widget.renderer,
            renderer_version: widget.renderer_version,
            group: widget.group,
            binding: widget.binding.into(),
            output: widget.output,
            time_mode: widget.time_mode,
        }
    }
}

impl From<Context> for SnapshotBindingV1 {
    fn from(binding: Context) -> Self {
        Self {
            namespace: binding.namespace,
            instance: binding.instance,
            instrument: binding.instrument,
            series: binding.series,
            timeframe: binding.timeframe,
        }
    }
}

impl From<SnapshotBindingV1> for Context {
    fn from(binding: SnapshotBindingV1) -> Self {
        Self {
            namespace: binding.namespace,
            instance: binding.instance,
            instrument: binding.instrument,
            series: binding.series,
            timeframe: binding.timeframe,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(seed: u32) -> SnapshotBindingV1 {
        SnapshotBindingV1 {
            namespace: "demo".into(),
            instance: "demo-GAZP".into(),
            instrument: "GAZP".into(),
            series: format!("fixture.daily.v1:{seed}"),
            timeframe: "d1".into(),
        }
    }

    fn sample() -> WorkspaceV1 {
        let grouped = WorkspaceWidgetV1 {
            id: "fast".into(),
            renderer: "candles.fast".into(),
            renderer_version: 1,
            group: Some("primary".into()),
            binding: binding(8),
            output: "ohlcv".into(),
            time_mode: "latest".into(),
        };
        let pinned = WorkspaceWidgetV1 {
            id: "comparison".into(),
            renderer: "future.renderer".into(),
            group: None,
            binding: SnapshotBindingV1 {
                instance: "main".into(),
                instrument: "SBER".into(),
                ..binding(1)
            },
            ..grouped.clone()
        };
        WorkspaceV1 {
            version: 1,
            id: "desktop.demo".into(),
            active: 1,
            watchlist: vec![pinned.binding.clone(), grouped.binding.clone()],
            tabs: vec![
                WorkspaceTabV1 {
                    name: "Overview".into(),
                    widgets: vec![grouped],
                },
                WorkspaceTabV1 {
                    name: "Comparison".into(),
                    widgets: vec![pinned],
                },
            ],
        }
    }

    #[test]
    fn portable_workspace_round_trip_preserves_contexts_and_unavailable_renderers() {
        let expected = sample();
        let bytes = encode_workspace_v1(expected.clone()).unwrap();
        let portable = wire::decode(&bytes).unwrap();
        assert_eq!(portable.active, 1);
        assert_eq!(
            portable.tabs[0].widgets[0].binding.series,
            "fixture.daily.v1:8"
        );
        assert_eq!(portable.tabs[1].widgets[0].renderer, "future.renderer");
        assert_eq!(portable.watchlist[0].instrument, "SBER");
        assert_eq!(
            decode_workspace_v1(wire::encode(&portable).unwrap()).unwrap(),
            expected
        );
    }

    #[test]
    fn presentation_negotiates_android_independently_of_binding() {
        let mut widget = sample().tabs[0].widgets[0].clone();
        widget.id = "another-instance".into();
        for spec in [widgets::FAST, widgets::SLOW, widgets::SPREAD] {
            widget.renderer = spec.renderer.into();
            widget.renderer_version = spec.version;
            widget.output = spec.output.into();
            let presentation = workspace_widget_v1(widget.clone()).unwrap();
            assert_eq!(presentation.title, spec.title);
            assert_eq!(presentation.overlays, spec.overlays);
            assert_eq!(presentation.spread, spec == widgets::SPREAD);
            assert_eq!(
                (presentation.min_width, presentation.min_height),
                (spec.min_width, spec.min_height)
            );
        }
        widget.renderer = widgets::JOURNAL.renderer.into();
        widget.output = widgets::JOURNAL.output.into();
        assert_eq!(workspace_widget_v1(widget.clone()), None);
        widget.renderer = widgets::SPREAD.renderer.into();
        widget.output = widgets::SPREAD.output.into();
        for invalid in [
            WorkspaceWidgetV1 {
                renderer: "unknown".into(),
                ..widget.clone()
            },
            WorkspaceWidgetV1 {
                renderer_version: 2,
                ..widget.clone()
            },
            WorkspaceWidgetV1 {
                output: "ohlcv".into(),
                ..widget.clone()
            },
            WorkspaceWidgetV1 {
                time_mode: "history".into(),
                ..widget.clone()
            },
        ] {
            assert_eq!(workspace_widget_v1(invalid), None);
        }
        for invalid_binding in [
            SnapshotBindingV1 {
                namespace: "live".into(),
                ..binding(8)
            },
            SnapshotBindingV1 {
                timeframe: "h1".into(),
                ..binding(8)
            },
            SnapshotBindingV1 {
                series: "fixture.daily.v1:08".into(),
                ..binding(8)
            },
        ] {
            assert!(workspace_widget_v1(WorkspaceWidgetV1 {
                binding: invalid_binding.clone(),
                ..widget.clone()
            })
            .is_some());
            assert_eq!(
                workspace_demo_bars_v1(invalid_binding),
                Err(WorkspaceV1Error::UnsupportedDemoBinding)
            );
        }
    }

    #[test]
    fn spread_ffi_delegates_missing_and_invalid_values() {
        for (periods, ema) in [
            (vec![21, 50], vec![Some(120.0), Some(100.0)]),
            (vec![50, 21], vec![Some(100.0), Some(120.0)]),
            (vec![21, 50], vec![None, Some(100.0)]),
            (vec![21], vec![Some(120.0)]),
            (vec![21, 50], vec![Some(f64::NAN), Some(100.0)]),
        ] {
            assert_eq!(
                workspace_spread_v1(periods.clone(), ema.clone()),
                widgets::ema_spread(&periods, &ema)
            );
        }
    }

    #[test]
    fn unsupported_versions_and_invalid_shapes_are_typed() {
        let original = sample();
        let unsupported = WorkspaceV1 {
            version: 2,
            ..original.clone()
        };
        assert_eq!(
            encode_workspace_v1(unsupported),
            Err(WorkspaceV1Error::UnsupportedVersion)
        );
        let bytes = encode_workspace_v1(original.clone()).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let (prefix, value) = text.split_once(r#""version""#).unwrap();
        let newer = format!(r#"{prefix}"version"{}"#, value.replacen('1', "2", 1));
        assert_eq!(
            decode_workspace_v1(newer.into_bytes()),
            Err(WorkspaceV1Error::UnsupportedVersion)
        );
        let invalid = WorkspaceV1 {
            active: u32::MAX,
            ..original
        };
        assert!(matches!(
            encode_workspace_v1(invalid),
            Err(WorkspaceV1Error::Invalid { .. })
        ));
        assert!(matches!(
            decode_workspace_v1(b"[]".to_vec()),
            Err(WorkspaceV1Error::Invalid { .. })
        ));
    }

    #[test]
    fn only_a_canonical_demo_daily_binding_resolves_bars() {
        for seed in [0, 8, u32::MAX] {
            let expected: Vec<_> = fixture::daily(seed, 260)
                .into_iter()
                .map(BarV2::from)
                .collect();
            assert_eq!(workspace_demo_bars_v1(binding(seed)).unwrap(), expected);
        }
        for invalid in [
            SnapshotBindingV1 {
                namespace: "live".into(),
                ..binding(8)
            },
            SnapshotBindingV1 {
                timeframe: "h1".into(),
                ..binding(8)
            },
            SnapshotBindingV1 {
                instance: "".into(),
                ..binding(8)
            },
            SnapshotBindingV1 {
                instrument: " ".into(),
                ..binding(8)
            },
        ] {
            assert_eq!(
                workspace_demo_bars_v1(invalid),
                Err(WorkspaceV1Error::UnsupportedDemoBinding)
            );
        }
        for series in [
            "fixture.daily.v1:",
            "fixture.daily.v1:08",
            "fixture.daily.v1:+8",
            "fixture.daily.v1:-1",
            "fixture.daily.v1:4294967296",
            "fixture.daily.v2:8",
            "https://example.invalid/prices",
        ] {
            assert_eq!(
                workspace_demo_bars_v1(SnapshotBindingV1 {
                    series: series.into(),
                    ..binding(8)
                }),
                Err(WorkspaceV1Error::UnsupportedDemoBinding)
            );
        }
    }
}
