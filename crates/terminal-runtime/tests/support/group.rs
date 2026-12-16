use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::{EmaFactory, Interval, SeriesBinding, Value};
use terminal_runtime::declarative::BoundGraph;

pub const GROUP: &[u8] = include_bytes!("../../../../instances/graphs/group.json");
pub const CAPABILITIES: &[&str] = &["model.linear"];
pub const BUDGET: usize = 8 * 1024 * 1024;

pub fn series() -> SeriesId {
    let mut series = SeriesId::stock("LOCAL", "DAILY", "SBER", "local.owner").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new("moex").unwrap(),
        version: 1,
    });
    assert!(series.is_explicit());
    series
}

pub fn binding(series: &SeriesId) -> SeriesBinding<'_> {
    SeriesBinding {
        input: "demo.sber.daily",
        series,
        ty: EmaFactory::DEFAULT_CLOSE,
        calendar_interval: Some(Interval::Day),
        time_policy: "owner.daily.v1",
    }
}

pub fn output(graph: &BoundGraph<'_>, member: &str, key: &str) -> Value {
    let index = graph
        .group()
        .unwrap()
        .members
        .iter()
        .flat_map(|m| m.outputs.iter().map(|name| (m.id.as_ref(), name.as_ref())))
        .position(|pair| pair == (member, key))
        .unwrap();
    graph.snapshot().values[index]
}
