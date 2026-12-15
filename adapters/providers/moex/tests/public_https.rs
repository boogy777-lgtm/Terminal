use terminal_provider_moex::daily_tqbr;

#[test]
#[ignore = "requires direct network access to verified public MOEX ISS"]
fn verified_sber_tqbr_december_2026() {
    let history = daily_tqbr("SBER", "2026-12-01", "2026-12-14").unwrap();
    assert_eq!(history.bars.first().unwrap().date, "2026-12-01");
    assert_eq!(history.bars.last().unwrap().date, "2026-12-14");
    assert_eq!(history.bars.len(), 14);
    assert!(history.series.starts_with("series/1/"));
    let last = history.bars.last().unwrap();
    println!(
        "verified ISS HTTPS: {} SBER TQBR bars, first {:?}, last {:?}, terminal receipt {}",
        history.bars.len(),
        history.bars.first().unwrap(),
        last,
        history.received_at
    );
}
