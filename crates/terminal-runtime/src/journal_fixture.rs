//! Shared daily candle inputs for runtime tests.
use terminal_application::{
    fixture,
    snapshot::{Binding, Quality},
};
use terminal_domain::Bar;

use crate::{ClosedBar, Profile};

pub(crate) fn profile() -> Profile {
    Profile {
        binding: Binding {
            namespace: "fixture".into(),
            instance: "one".into(),
            instrument: "test".into(),
            series: "daily".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![2],
        quality: Quality::Demo,
        budget: 4 * 1024 * 1024,
    }
}

pub(crate) fn close(index: usize) -> ClosedBar {
    let value = (index as i64 + 1) * 100;
    ClosedBar {
        bar: Bar {
            date: fixture::daily(2, index + 1).pop().unwrap().bar.date,
            open: value,
            high: value,
            low: value,
            close: value,
            volume: 1,
        },
        revision: 1,
        available_at: index as i64 + 1,
    }
}
