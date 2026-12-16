use terminal_provider_moex::{daily_tqbr, daily_tqbr_series};

#[test]
fn shared_series_constructor_works_offline() {
    assert_eq!(
        daily_tqbr_series("SBER").unwrap().key(),
        "series/1/4:MOEX4:TQBR4:SBER5:stock7:candles5:trade8:currency3:RUB5:share3:raw8:calendar3:day1:18:calendar26:moex-tqbr-moscow-civil-day1:18:provider8:moex.iss"
    );
    assert!(daily_tqbr_series("sber").is_err());
}

#[test]
#[ignore = "requires direct network access to verified public MOEX ISS"]
fn verified_sber_tqbr_december_2026() {
    let history = daily_tqbr("SBER", "2026-12-01", "2026-12-14").unwrap();
    assert_eq!(history.bars.first().unwrap().0.date, "2026-12-01");
    assert_eq!(history.bars.last().unwrap().0.date, "2026-12-14");
    assert_eq!(history.bars.len(), 14);
    assert_eq!(history.final_bars().count(), history.bars.len());
    assert_eq!(history.series, daily_tqbr_series("SBER").unwrap().key());
    let last = history.bars.last().unwrap();
    println!(
        "verified ISS HTTPS: {} SBER TQBR bars, first {:?}, last {:?}, terminal receipt {}",
        history.bars.len(),
        history.bars.first().unwrap(),
        last,
        history.received_at
    );
}
