//! Independent RND-005 financial fixture engine, not product/account/tax advice.
pub mod rational;
pub use rational::{Check, Q};
use serde_json::{json, Value};
use std::cmp::Ordering;
fn q(v: &Value) -> Check<Q> {
    Q::from(v)
}
fn n(v: i128) -> Q {
    Q::integer(v).unwrap()
}
fn txt<'a>(v: &'a Value, k: &str) -> Check<&'a str> {
    v[k].as_str().ok_or("shape")
}
fn pos(v: Q) -> Check<Q> {
    if v.sign() <= 0 {
        Err("range")
    } else {
        Ok(v)
    }
}
fn nonneg(v: Q) -> Check<Q> {
    if v.sign() < 0 {
        Err("range")
    } else {
        Ok(v)
    }
}
fn quantity(v: Q) -> Check<Q> {
    v.int()?;
    pos(v)
}
fn side(v: Q) -> Check<Q> {
    if v != n(1) && v != n(-1) {
        Err("side")
    } else {
        Ok(v)
    }
}
fn ratio(v: Q) -> Check<Q> {
    v.checked_div(n(100))
}
fn pct(v: Q) -> Check<Q> {
    v.checked_mul(n(100))
}
fn val(v: Vec<Q>) -> Value {
    Value::Array(v.into_iter().map(Q::json).collect())
}
fn arr(x: &Value, len: usize) -> Check<&Vec<Value>> {
    let a = x.as_array().ok_or("shape")?;
    if a.len() != len {
        return Err("shape");
    }
    Ok(a)
}
pub fn sizing(x: &Value) -> Check<Value> {
    let a = arr(x, 8)?;
    let cap = nonneg(q(&a[0])?)?;
    let risk = nonneg(ratio(q(&a[1])?)?)?;
    if risk.cmp_checked(Q::ONE)? == Ordering::Greater {
        return Err("range");
    }
    let side = side(q(&a[2])?)?;
    let entry = q(&a[3])?;
    let goal = q(&a[4])?;
    let stop = q(&a[5])?;
    let mult = pos(q(&a[6])?)?;
    let margin = pos(q(&a[7])?)?;
    size_values(cap, risk, side, entry, goal, stop, mult, margin)
}
#[allow(clippy::too_many_arguments)]
fn size_values(
    cap: Q,
    risk: Q,
    side: Q,
    entry: Q,
    goal: Q,
    stop: Q,
    mult: Q,
    margin: Q,
) -> Check<Value> {
    let loss = pos(side
        .checked_mul(entry.checked_sub(stop)?)?
        .checked_mul(mult)?)?;
    let profit = goal
        .checked_sub(entry)?
        .checked_mul(mult)?
        .checked_mul(side)?;
    if profit.sign() < 0 {
        return Err("range");
    }
    let qty = cap
        .checked_mul(risk)?
        .checked_div(loss)?
        .min(cap.checked_div(margin)?)?
        .floor_nonnegative()?;
    Ok(val(vec![
        qty,
        margin.checked_mul(qty)?,
        profit.checked_mul(qty)?,
        loss.checked_mul(qty)?,
    ]))
}
#[derive(Clone, Debug)]
pub struct Leg {
    kind: String,
    k: Q,
    p: Q,
    qty: Q,
    mult: Q,
}
fn legs(x: &Value) -> Check<Vec<Leg>> {
    let a = x["legs"].as_array().ok_or("shape")?;
    if a.is_empty() || a.len() > 100 {
        return Err("shape");
    }
    a.iter()
        .map(|l| {
            let a = arr(l, 5)?;
            let kind = a[0].as_str().ok_or("shape")?;
            if !matches!(kind, "call" | "put" | "fut") {
                return Err("kind");
            }
            let k = nonneg(q(&a[1])?)?;
            let p = nonneg(q(&a[2])?)?;
            let qty = q(&a[3])?;
            if qty.int()? == 0 {
                return Err("range");
            }
            let mult = pos(q(&a[4])?)?;
            Ok(Leg {
                kind: kind.into(),
                k,
                p,
                qty,
                mult,
            })
        })
        .collect()
}
fn payoff(l: &[Leg], spot: Q) -> Check<Q> {
    nonneg(spot)?;
    l.iter().try_fold(Q::ZERO, |sum, l| {
        let diff = spot.checked_sub(l.k)?;
        let intrinsic = match l.kind.as_str() {
            "call" => diff.max(Q::ZERO)?,
            "put" => diff.negated().max(Q::ZERO)?,
            _ => diff,
        };
        sum.checked_add(
            intrinsic
                .checked_sub(l.p)?
                .checked_mul(l.qty)?
                .checked_mul(l.mult)?,
        )
    })
}
pub fn options(x: &Value) -> Check<Value> {
    let l = legs(x)?;
    let a = x["spots"].as_array().ok_or("shape")?;
    if a.len() > 10000 {
        return Err("shape");
    }
    Ok(val(a
        .iter()
        .map(|s| payoff(&l, q(s)?))
        .collect::<Check<Vec<_>>>()?))
}
fn push_unique_sorted(v: &mut Vec<Q>, x: Q) -> Check<()> {
    for i in 0..v.len() {
        match x.cmp_checked(v[i])? {
            Ordering::Equal => return Ok(()),
            Ordering::Less => {
                v.insert(i, x);
                return Ok(());
            }
            _ => {}
        }
    }
    v.push(x);
    Ok(())
}
pub fn option_roots(x: &Value) -> Check<Value> {
    let l = legs(x)?;
    let mut cuts = vec![Q::ZERO];
    for leg in &l {
        if leg.kind != "fut" {
            push_unique_sorted(&mut cuts, leg.k)?;
        }
    }
    let mut roots = Vec::new();
    for w in cuts.windows(2) {
        let [a, b] = [w[0], w[1]];
        let u = payoff(&l, a)?;
        let v = payoff(&l, b)?;
        if u.sign() == 0 && v.sign() == 0 {
            return Err("non-isolated");
        }
        if u.sign() == 0 {
            push_unique_sorted(&mut roots, a)?
        }
        if v.sign() == 0 {
            push_unique_sorted(&mut roots, b)?
        }
        if u.sign() * v.sign() == -1 {
            let root = a.checked_sub(
                u.checked_mul(b.checked_sub(a)?)?
                    .checked_div(v.checked_sub(u)?)?,
            )?;
            push_unique_sorted(&mut roots, root)?;
        }
    }
    let a = *cuts.last().unwrap();
    let u = payoff(&l, a)?;
    let slope = payoff(&l, a.checked_add(Q::ONE)?)?.checked_sub(u)?;
    if slope.sign() == 0 && u.sign() == 0 {
        return Err("non-isolated");
    }
    if u.sign() == 0 {
        push_unique_sorted(&mut roots, a)?
    } else if slope.sign() * u.sign() == -1 {
        push_unique_sorted(&mut roots, a.checked_sub(u.checked_div(slope)?)?)?;
    }
    Ok(val(roots))
}
pub fn funding(x: &Value) -> Check<Value> {
    if txt(x, "currency")? != "RUB" {
        return Err("currency_mismatch");
    }
    let stage = txt(x, "stage")?;
    if !matches!(stage, "indicative" | "final") {
        return Err("stage");
    }
    let side = side(q(&x["side"])?)?;
    let qty = quantity(q(&x["count"])?)?;
    let mult = pos(q(&x["multiplier"])?)?;
    let price = pos(q(&x["price"])?)?;
    let unit = txt(x, "rate_unit")?;
    if !matches!(unit, "percent" | "fraction" | "points") {
        return Err("unit");
    }
    if stage == "indicative" {
        if !x["rate"].is_null() {
            q(&x["rate"])?;
        }
        return Ok(Value::Null);
    }
    if x["rate"].is_null() {
        return Err("unknown_rate");
    }
    let rate = q(&x["rate"])?;
    let points = match unit {
        "percent" => price.checked_mul(ratio(rate)?)?,
        "fraction" => price.checked_mul(rate)?,
        _ => rate,
    };
    Ok(side
        .negated()
        .checked_mul(qty)?
        .checked_mul(mult)?
        .checked_mul(points)?
        .json())
}
pub fn funding_period(x: &Value) -> Check<Value> {
    let from = txt(x, "from")?;
    let to = txt(x, "to")?;
    if !date(from) || !date(to) || from > to {
        return Err("date");
    }
    let side = side(q(&x["side"])?)?;
    let qty = quantity(q(&x["count"])?)?;
    let mult = pos(q(&x["multiple"])?)?;
    let price = pos(q(&x["price"])?)?;
    let a = x["published"].as_array().ok_or("shape")?;
    let mut sum = Q::ZERO;
    let mut days = std::collections::BTreeSet::new();
    for d in a {
        let row = arr(d, 2)?;
        let day = row[0].as_str().ok_or("date")?;
        if !date(day) {
            return Err("date");
        }
        if day < from || day > to {
            continue;
        }
        if !days.insert(day) {
            return Err("duplicate");
        }
        sum = sum.checked_add(q(&row[1])?)?;
    }
    if days.is_empty() {
        return Ok(json!([null, null, null]));
    }
    let signed = side.negated().checked_mul(sum)?;
    let percent = pct(signed.checked_div(price)?)?;
    Ok(val(vec![
        signed.checked_mul(qty)?.checked_mul(mult)?,
        percent,
        percent
            .checked_mul(n(252))?
            .checked_div(n(days.len() as i128))?,
    ]))
}
pub fn savings(x: &Value) -> Check<Value> {
    let a = arr(x, 5)?;
    let p = nonneg(q(&a[0])?)?;
    let r = q(&a[1])?.checked_div(n(1200))?;
    let m = nonneg(q(&a[2])?)?;
    let months = q(&a[3])?.int()?;
    if !(1..=1200).contains(&months) {
        return Err("range");
    }
    let step = pos(Q::ONE.checked_add(r)?)?;
    let mut g = Q::ONE;
    let mut factor = Q::ZERO;
    for _ in 0..months {
        g = g.checked_mul(step)?;
        factor = factor.checked_mul(step)?.checked_add(Q::ONE)?;
    }
    if a[4].is_null() {
        Ok(val(vec![
            p.checked_add(m.checked_mul(n(months))?)?,
            p.checked_mul(g)?.checked_add(m.checked_mul(factor)?)?,
        ]))
    } else {
        Ok(val(vec![nonneg(q(&a[4])?)?
            .checked_sub(p.checked_mul(g)?)?
            .checked_div(factor)?
            .max(Q::ZERO)?]))
    }
}
fn date(v: &str) -> bool {
    chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok()
}
pub fn bond_schedule(x: &Value) -> Check<Value> {
    let issue = txt(x, "issue")?;
    let currency = txt(x, "currency")?;
    if issue.is_empty() {
        return Err("issue_mismatch");
    }
    if currency != "RUB" {
        return Err("currency_mismatch");
    }
    let mut remaining = pos(q(&x["nominal"])?)?;
    let horizon = txt(x, "horizon")?;
    if !date(horizon) {
        return Err("date");
    }
    let offer = x["exercised_offer"].as_str();
    if offer.is_some_and(|d| !date(d) || d > horizon) {
        return Err("date");
    }
    let a = x["events"].as_array().ok_or("shape")?;
    if a.len() > 10000 {
        return Err("shape");
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut events = Vec::new();
    for event in a {
        if txt(event, "issue")? != issue {
            return Err("issue_mismatch");
        }
        if txt(event, "currency")? != currency {
            return Err("currency_mismatch");
        }
        let d = txt(event, "date")?;
        let kind = txt(event, "kind")?;
        if !date(d) {
            return Err("date");
        }
        if !matches!(kind, "coupon" | "amortization" | "offer") {
            return Err("kind");
        }
        if !seen.insert((d, kind)) {
            return Err("duplicate");
        }
        if d <= horizon && offer.is_none_or(|o| d <= o) && (kind != "offer" || offer == Some(d)) {
            events.push((d, kind, event));
        }
    }
    events.sort_by_key(|(d, kind, _)| {
        (
            *d,
            match *kind {
                "coupon" => 0,
                "amortization" => 1,
                _ => 2,
            },
        )
    });
    let mut rows = Vec::new();
    let mut exercised = false;
    for (d, kind, e) in events {
        let amount = if e["amount"].is_null() {
            return Err("unknown_amount");
        } else {
            nonneg(q(&e["amount"])?)?
        };
        match kind {
            "amortization" => {
                if amount.cmp_checked(remaining)? == Ordering::Greater {
                    return Err("over_amortization");
                }
                remaining = remaining.checked_sub(amount)?;
            }
            "offer" => {
                remaining = Q::ZERO;
                exercised = true
            }
            _ => {}
        }
        rows.push(
            json!({"date":d,"kind":kind,"amount":amount.text(),"remaining":remaining.text()}),
        );
    }
    if offer.is_some() && !exercised {
        return Err("missing_offer");
    }
    Ok(json!({"rows":rows,"remaining":remaining.text()}))
}
pub fn original(c: &Value) -> Check<Value> {
    let x = &c["input"];
    let id = txt(c, "id")?;
    match txt(c, "family")? {
        "F" | "S" => sizing(x),
        "A" => savings(x),
        "P" => funding_period(x),
        "O" if id == "O08" => {
            let l = legs(x)?;
            if l.iter().all(|l| l.p.sign() == 0) {
                Ok(json!([null]))
            } else {
                Err("unknown_iv")
            }
        }
        "O" => options(x),
        "B" => match id {
            "B01" => {
                let price = pos(q(&x["price"])?)?;
                let coupon = q(&x["coupon"])?;
                let face = q(&x["face"])?;
                if q(&x["years"])? != Q::ONE {
                    return Err("scope");
                }
                let gross = face.checked_add(coupon)?.checked_div(price)?;
                let after = face
                    .checked_add(
                        coupon.checked_mul(Q::ONE.checked_sub(ratio(q(&x["taxPct"])?)?)?)?,
                    )?
                    .checked_div(price)?;
                Ok(val(vec![
                    pct(gross.checked_sub(Q::ONE)?)?,
                    pct(after.checked_sub(Q::ONE)?)?,
                    Q::ONE.checked_div(gross)?,
                ]))
            }
            "B02" => Ok(val(vec![pct(q(&x["cash"])?
                .checked_div(Q::ONE.checked_add(ratio(q(&x["yieldPct"])?)?)?)?
                .checked_div(q(&x["face"])?)?)?])),
            "B03" => {
                let a = arr(x, 5)?;
                Ok(val(vec![
                    q(&a[0])?,
                    q(&a[2])?,
                    q(&a[1])?.checked_mul(q(&a[4])?)?.checked_div(q(&a[3])?)?,
                    n(1000).checked_sub(q(&a[2])?)?,
                ]))
            }
            "B04" => {
                let a = arr(x, 6)?;
                let face = q(&a[0])?;
                let coupon = q(&a[4])?;
                let cost = face
                    .checked_mul(ratio(q(&a[1])?)?)?
                    .checked_mul(Q::ONE.checked_add(ratio(q(&a[2])?)?)?)?
                    .checked_add(q(&a[3])?)?;
                let taxable = coupon
                    .checked_sub(cost.checked_sub(face)?.max(Q::ZERO)?)?
                    .max(Q::ZERO)?;
                Ok(val(vec![
                    cost,
                    face.checked_add(coupon)?
                        .checked_sub(taxable.checked_mul(ratio(q(&a[5])?)?)?)?,
                ]))
            }
            _ => Err("kind"),
        },
        _ => Err("kind"),
    }
}
pub fn extended(c: &Value) -> Check<Value> {
    let x = &c["input"];
    match txt(c, "kind")? {
        "sizing" => sizing(x),
        "savings" => savings(x),
        "option" => options(x),
        "option_roots" => option_roots(x),
        "funding" => funding(x),
        "bond_schedule" => bond_schedule(x),
        "published_funding" => published_funding(x),
        "sizing_ticks" => sizing_ticks(x),
        "option_contract" => option_contract(x),
        "estimated_accrual" => estimated_accrual(x),
        "display_round" => display_round(x),
        "offer_price" => offer_price(x),
        _ => Err("kind"),
    }
}
#[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
pub mod journal;
pub mod probe;
pub mod revisions;
#[no_mangle]
pub extern "C" fn case_count() -> u32 {
    probe::cases().len() as u32
}
#[no_mangle]
pub extern "C" fn mismatch_count() -> u32 {
    probe::cases().iter().filter(|x| x["pass"] != true).count() as u32
}
/// Published signed monetary amount versus analytical rate are distinct contracts.
/// Lot is applied only to amount per underlying, never to an amount already per contract.
pub fn published_funding(x: &Value) -> Check<Value> {
    if txt(x, "currency")? != "RUB" {
        return Err("currency_mismatch");
    }
    let basis = txt(x, "amount_unit")?;
    let factor = match basis {
        "rub_per_underlying" => pos(q(&x["lot"])?)?,
        "rub_per_contract" => Q::ONE,
        _ => return Err("unit"),
    };
    let side = side(q(&x["side"])?)?;
    let count = quantity(q(&x["count"])?)?;
    match txt(x, "stage")? {
        "indicative" => {
            if !x["amount"].is_null() {
                q(&x["amount"])?;
            }
            Ok(Value::Null)
        }
        "final" => {
            if x["amount"].is_null() {
                return Err("unknown_amount");
            }
            Ok(side
                .negated()
                .checked_mul(count)?
                .checked_mul(factor)?
                .checked_mul(q(&x["amount"])?)?
                .json())
        }
        _ => Err("stage"),
    }
}
pub fn sizing_ticks(x: &Value) -> Check<Value> {
    let tick = pos(q(&x["tick"])?)?;
    let e = q(&x["entry"])?;
    let target = q(&x["target"])?;
    let stop = q(&x["stop"])?;
    for p in [e, target, stop] {
        if p.checked_div(tick)?.int().is_err() {
            return Err("off_tick");
        }
    }
    let (mult, margin) = match txt(x, "asset")? {
        "future" => (
            pos(q(&x["tick_value"])?)?.checked_div(tick)?,
            pos(q(&x["margin"])?)?,
        ),
        "share" => {
            let l = quantity(q(&x["lot"])?)?;
            (l, pos(e)?.checked_mul(l)?)
        }
        _ => return Err("kind"),
    };
    let cap = nonneg(q(&x["capital"])?)?;
    let risk = nonneg(ratio(q(&x["risk"])?)?)?;
    if risk.cmp_checked(Q::ONE)? == Ordering::Greater {
        return Err("range");
    }
    size_values(
        cap,
        risk,
        side(q(&x["side"])?)?,
        e,
        target,
        stop,
        mult,
        margin,
    )
}
/// Terminal expiry payoff scenario. It does not value a live option before expiry.
pub fn option_contract(x: &Value) -> Check<Value> {
    let underlying = txt(x, "underlying")?;
    let series = txt(x, "series")?;
    let expiry = txt(x, "expiry")?;
    let as_of = txt(x, "as_of")?;
    let exercise = txt(x, "exercise_at")?;
    if !date(expiry) || !date(as_of) || !date(exercise) || as_of > expiry || exercise != expiry {
        return Err("expiry");
    }
    if txt(x, "currency")? != "RUB" {
        return Err("currency_mismatch");
    }
    let a = x["contracts"].as_array().ok_or("shape")?;
    let mut l = Vec::new();
    for c in a {
        if txt(c, "underlying")? != underlying
            || txt(c, "series")? != series
            || txt(c, "expiry")? != expiry
        {
            return Err("series_mismatch");
        }
        if txt(c, "currency")? != "RUB" {
            return Err("currency_mismatch");
        }
        l.push(c["leg"].clone())
    }
    options(&json!({"legs":l,"spots":x["spots"]}))
}
/// Explicit estimated accrual brought to the exercise date, not a confirmed coupon payment.
pub fn estimated_accrual(x: &Value) -> Check<Value> {
    let begin =
        chrono::NaiveDate::parse_from_str(txt(x, "begin")?, "%Y-%m-%d").map_err(|_| "date")?;
    let end = chrono::NaiveDate::parse_from_str(txt(x, "end")?, "%Y-%m-%d").map_err(|_| "date")?;
    let offer =
        chrono::NaiveDate::parse_from_str(txt(x, "offer")?, "%Y-%m-%d").map_err(|_| "date")?;
    if begin >= end || offer < begin || offer > end {
        return Err("date");
    }
    let (coupon, state) = if x["coupon"].is_null() {
        if x["allow_estimate"] != true || x["previous_coupon"].is_null() {
            return Err("unknown_amount");
        }
        (
            nonneg(q(&x["previous_coupon"])?)?,
            "estimated_previous_coupon",
        )
    } else {
        (nonneg(q(&x["coupon"])?)?, "prorated_known_coupon")
    };
    let elapsed = n((offer - begin).num_days() as i128);
    let total = n((end - begin).num_days() as i128);
    Ok(
        json!({"accrued":coupon.checked_mul(elapsed)?.checked_div(total)?.text(),"status":state,"elapsed_days":elapsed.text(),"total_days":total.text()}),
    )
}
pub fn display_round(x: &Value) -> Check<Value> {
    let places = x["places"].as_u64().ok_or("shape")?;
    if places > 12 {
        return Err("range");
    }
    let factor = n(10_i128.pow(places as u32));
    let a = q(&x["amount"])?;
    let magnitude = a.max(a.negated())?;
    let rounded = magnitude
        .checked_mul(factor)?
        .checked_add(Q::decimal("0.5")?)?
        .floor_nonnegative()?
        .checked_div(factor)?;
    Ok(if a.sign() < 0 {
        rounded.negated()
    } else {
        rounded
    }
    .json())
}
/// Resolve explicitly tagged offer quote. Percent must state the face base; never infer from field name.
pub fn offer_price(x: &Value) -> Check<Value> {
    if txt(x, "currency")? != "RUB" {
        return Err("currency_mismatch");
    }
    let price = if x["price"].is_null() {
        return Err("unknown_amount");
    } else {
        nonneg(q(&x["price"])?)?
    };
    match txt(x, "unit")? {
        "cash_per_bond" => Ok(price.json()),
        "percent_of_remaining_face" => Ok(pos(q(&x["remaining_face"])?)?
            .checked_mul(ratio(price)?)?
            .json()),
        _ => Err("unit"),
    }
}

/// Non-cryptographic deterministic check over exact serialized output, including rational strings.
pub fn fingerprint_rows(rows: &[Value]) -> u64 {
    serde_json::to_vec(rows)
        .unwrap()
        .iter()
        .fold(0xcbf29ce484222325u64, |h, x| {
            (h ^ u64::from(*x)).wrapping_mul(0x100000001b3)
        })
}
#[no_mangle]
pub extern "C" fn result_fingerprint() -> u64 {
    fingerprint_rows(&probe::cases())
}
