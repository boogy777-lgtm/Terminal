#[cfg(test)]
mod terminal_probe {
    use super::*;
    use serde_json::{json, Value};
    use std::collections::HashMap;

    fn packet(value: &Value) -> TradingViewPacket {
        TradingViewPacket {
            packet_type: value["m"].as_str().unwrap().to_owned(),
            data: Some(value["p"].as_array().unwrap().clone()),
        }
    }

    #[test]
    fn quotes() {
        let packets: Vec<Value> =
            serde_json::from_str(include_str!("terminal_probe.json")).unwrap();
        let expected = [None, None, Some((101.0, 0.25)), None, Some((102.0, 0.5))];
        assert_eq!(packets.len(), expected.len());
        let mut state = HashMap::new();
        for (input, expected) in packets.iter().zip(expected) {
            let result = parse_last_price(packet(input), &mut state);
            match (result, expected) {
                (None, None) => {}
                (Some(quote), Some((price, change))) => {
                    assert_eq!(quote.symbol, "MOEX:SBER");
                    assert_eq!((quote.price, quote.change), (price, change));
                    assert_eq!(quote.timestamp, None);
                    assert_eq!(quote.volume, 0.0);
                }
                _ => panic!("unexpected quote emission"),
            }
        }
    }

    #[test]
    fn malformed_ohlcv() {
        let input = packet(&json!({"m":"timescale_update","p":["cs_demo",
        {"$prices":{"s":[
            {"v":["bad",null,{},[],false,"not-volume"]},
            {"v":[12,1]},
            {"v":"not-an-array"}
        ]}}]}));
        let bars = parse_timescale_update(&input);
        assert_eq!(bars.len(), 2);
        assert_eq!(
            (
                bars[0].timestamp,
                bars[0].open,
                bars[0].high,
                bars[0].low,
                bars[0].close,
                bars[0].volume
            ),
            (0, 0.0, 0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(
            (
                bars[1].timestamp,
                bars[1].open,
                bars[1].high,
                bars[1].low,
                bars[1].close,
                bars[1].volume
            ),
            (12, 1.0, 0.0, 0.0, 0.0, 0.0)
        );
    }
}
