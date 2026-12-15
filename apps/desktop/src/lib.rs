//! Platform presentation state. No analytics, subscriptions or GUI handles in the profile.
pub mod model;
pub mod profile;
pub mod remote;
pub mod workspace;

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};
use terminal_application::{
    ReviewedSeries, analyze_reviewed_v1, fixture,
    snapshot::{AnalysisQueries, Binding, Quality, Snapshot},
};
use terminal_domain::multiscale::TimedBar;
use terminal_runtime::{BATCH, ClosedBar, Profile, Runtime};
use terminal_storage::memory::MemoryJournal;

pub const PERIODS: [i32; 5] = [9, 21, 50, 100, 200];
pub const BARS: usize = 260;

/// Synthetic instruments only. None of these identifiers is a live market route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Symbol {
    Sber,
    Gazp,
    Lkoh,
    Ydex,
    Mgnt,
    Rosn,
}

impl Symbol {
    pub const ALL: [Self; 6] = [
        Self::Sber,
        Self::Gazp,
        Self::Lkoh,
        Self::Ydex,
        Self::Mgnt,
        Self::Rosn,
    ];

    pub fn identity(self) -> (&'static str, &'static str, u32) {
        match self {
            Self::Sber => ("SBER", "Сбербанк", 1),
            Self::Gazp => ("GAZP", "Газпром", 8),
            Self::Lkoh => ("LKOH", "Лукойл", 17),
            Self::Ydex => ("YDEX", "Яндекс", 26),
            Self::Mgnt => ("MGNT", "Магнит", 37),
            Self::Rosn => ("ROSN", "Роснефть", 49),
        }
    }

    pub fn ticker(self) -> &'static str {
        self.identity().0
    }

    pub fn binding(self) -> Binding {
        let (ticker, _, seed) = self.identity();
        Binding {
            namespace: "demo".into(),
            instance: if self == Self::Sber {
                "main".into()
            } else {
                format!("demo-{ticker}")
            },
            instrument: ticker.into(),
            series: format!("fixture.daily.v1:{seed}"),
            timeframe: "d1".into(),
        }
    }
}

/// A frozen publication; the charts and quote must be from the same replay.
pub struct Publication {
    current: Arc<Snapshot>,
    chart: ReviewedSeries,
}

impl Publication {
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.current
    }

    pub fn reviewed(&self) -> &ReviewedSeries {
        &self.chart
    }

    fn replay(symbol: Symbol, bars: &[TimedBar]) -> Result<Self, Box<dyn std::error::Error>> {
        let profile = Profile {
            binding: symbol.binding(),
            revision: 1,
            periods: PERIODS.to_vec(),
            quality: Quality::Demo,
            budget: 64 * 1024 * 1024,
        };
        let mut engine = Runtime::open(MemoryJournal::default(), profile)?;
        for (page, batch) in bars.chunks(BATCH).enumerate() {
            let input: Vec<_> = batch
                .iter()
                .enumerate()
                .map(|(i, b)| ClosedBar {
                    bar: b.bar.clone(),
                    revision: 1,
                    // Same synthetic availability as the daemon, first close 2024-01-02T00:00Z.
                    available_at: 1_704_153_600 + (page * BATCH + i) as i64 * 86_400,
                })
                .collect();
            engine.ingest(&input)?;
        }
        let current = engine.snapshot().ok_or("no published daily snapshot")?;
        // The runtime query exposes the last quote; the bounded chart and journal
        // are application reads over the exact same immutable fixture.
        let reviewed = analyze_reviewed_v1("d1", bars, &PERIODS)?;
        let [chart] = reviewed
            .try_into()
            .map_err(|_| "unexpected daily targets")?;
        let last = chart.series.points.last().ok_or("empty daily chart")?;
        if chart.series.points.len() != BARS
            || current.seq != BARS as u64
            || current.quality != Quality::Demo
            || current.as_of != last.bar.bar.date
            || current.close != last.bar.bar.close
            || !current
                .ema
                .iter()
                .copied()
                .eq(PERIODS.into_iter().zip(last.ema.iter().copied()))
        {
            return Err("runtime snapshot and reviewed chart differ".into());
        }
        Ok(Self { current, chart })
    }
}

/// Built once before the event loop. Each demo binding opens one runtime and
/// reads its snapshot once; no runtime, journal or provider survives preload.
pub struct Snapshots(BTreeMap<Symbol, Arc<Publication>>);

impl Snapshots {
    pub fn demo() -> Result<Self, Box<dyn std::error::Error>> {
        let mut snapshots = BTreeMap::new();
        for symbol in Symbol::ALL {
            let bars = fixture::daily(symbol.identity().2, BARS);
            snapshots.insert(symbol, Arc::new(Publication::replay(symbol, &bars)?));
        }
        Ok(Self(snapshots))
    }

    pub fn publication(&self, symbol: Symbol) -> &Arc<Publication> {
        &self.0[&symbol]
    }

    pub fn get(&self, symbol: Symbol) -> &ReviewedSeries {
        self.publication(symbol).reviewed()
    }

    pub fn snapshot(&self, symbol: Symbol) -> &Arc<Snapshot> {
        self.publication(symbol).snapshot()
    }
}
