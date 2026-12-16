//! Read side shared by embedded clients and headless adapters.
use std::sync::Arc;

/// FerroChart 0.8.0 EMA, ATR and RSI profile.
pub const GRAPH_VERSION: &str = "2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub namespace: String,
    pub instance: String,
    pub instrument: String,
    /// Full series identity, including provider, basis and adjustments.
    pub series: String,
    pub timeframe: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Demo,
    Historical,
    Reconstructed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub binding: Binding,
    pub seq: u64,
    pub config_revision: u64,
    pub as_of: String,
    pub available_at: i64,
    pub quality: Quality,
    /// Both close and EMA are in 1/10000 price units.
    pub close: i64,
    pub ema: Vec<(i32, Option<f64>)>,
    pub atr: Option<f64>,
    pub rsi: Option<f64>,
}

pub trait AnalysisQueries {
    fn snapshot(&self) -> Option<Arc<Snapshot>>;
}

/// Never compare market sequence numbers across different configuration revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub seq: u64,
    pub config_revision: u64,
}

impl Snapshot {
    /// Identity includes the graph version for publications, alerts and forecast history.
    pub fn id(&self) -> String {
        use std::fmt::Write;

        let b = &self.binding;
        let mut key = format!("v{GRAPH_VERSION}:");
        // A provider key can itself contain a delimiter. Lengths count UTF-8 bytes.
        for part in [
            &b.namespace,
            &b.instance,
            &b.instrument,
            &b.series,
            &b.timeframe,
        ] {
            write!(key, "{}:{part}", part.len()).unwrap();
        }
        write!(key, ":{}:{}", self.config_revision, self.seq).unwrap();
        key
    }

    pub fn cursor(&self) -> Cursor {
        Cursor {
            seq: self.seq,
            config_revision: self.config_revision,
        }
    }
}

pub enum Delivery {
    Unchanged,
    Next(Arc<Snapshot>),
    Resync(Arc<Snapshot>),
}

pub trait AnalysisSubscriptions {
    type Subscription;
    type Error;
    fn subscribe(&self) -> Result<Self::Subscription, Self::Error>;
}
