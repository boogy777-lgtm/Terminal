//! Chronological evaluation on deterministic synthetic fixtures, not a forecast.
#[path = "../tests/support/mod.rs"]
mod support;

use support::{
    ema_rejected_fixture, ema_rejected_plan, ema_short_dataset, ema_short_rows, late_label_plan,
    macro_fixture, observe, plan, MacroCase, FOLDS, MACRO_SNAPSHOT_AS_OF,
};
use terminal_research::evaluation::{walk_forward, FoldReport, Plan, Status};
use terminal_research::hypotheses::Definition;
use terminal_research::{Dataset, Error};

fn main() -> Result<(), Error> {
    let data = macro_fixture(MacroCase::Aligned);
    let setup = plan(&FOLDS);
    let report = walk_forward(&data, setup)?;
    let Definition::MacroLeadLag(rule) = &report.scope.definition else {
        unreachable!("the main fixture is MacroLeadLag");
    };

    println!("Walk-forward на синтетических данных. Не торговый прогноз.");
    println!(
        "{} | набор {} | модель {} | {}",
        report.scope.definition.id(),
        report.dataset_revision,
        report.model_version,
        status(report.status)
    );
    println!(
        "Цель: {} ({:?}), UP при r > {}, DOWN при r < -{}, иначе FLAT.",
        report.scope.target.series, rule.target_change, rule.threshold, rule.threshold
    );
    println!(
        "Фактор: {} ({:?}); связь {}; горизонт={}, лаг={} интервал, max_age={}.",
        rule.factor.series,
        rule.factor_change,
        if rule.inverse {
            "обратная"
        } else {
            "прямая"
        },
        rule.target_span,
        rule.lag,
        rule.max_age
    );
    println!(
        "Время — индексы синтетических минут ({}) | snapshot_as_of={} | as_of={} | N={} | покрытие до t={}.",
        report.scope.timeframe, MACRO_SNAPSHOT_AS_OF, report.as_of, data.examples.len(),
        data.covered_until.map_or_else(|| "—".into(), |at| at.to_string())
    );
    println!(
        "Признак берётся из точного предыдущего интервала; event_at ≤ available_at ≤ decision_at."
    );
    println!("Например, фактор [13,14) известен при t=16 и не используется в решении t=14.");
    println!("Окна [начало, конец) заданы по decision_at; тесты разных фолдов не пересекаются.");
    println!(
        "Обучающие окна разных фолдов могут пересекаться. Purge: target_at ≥ конец окна − gap."
    );
    println!(
        "Для train/cal метка должна быть известна строго до конца окна; для test — не позже as_of."
    );
    println!(
        "gap={} | минимум train/cal/test={}/{}/{} | test на направление ≥ {} | выигрыш Brier ≥ {} | эффект ≥ {}",
        report.gap, setup.min_train, setup.min_calibration, setup.min_test, setup.min_test_per_direction,
        setup.min_brier_gain, setup.min_effect
    );
    println!("Baseline: частоты train без признака (ablation единственного фактора). Вес выбирается на cal, не на test.");
    println!("Reliability на test: бины 0–4 ширины 0.2 (последний включает 1); ниже только непустые бины.");

    for (i, result) in report.folds.iter().enumerate() {
        print_fold(i + 1, result);
    }
    if let Some((lo, hi)) = report.effect_range {
        println!(
            "\nРазброс эффекта на test по фолдам: [{lo:.3}, {hi:.3}] (не доверительный интервал)."
        );
    }

    println!("\nОтрицательные контроли (метрики не заменяются заглушками):");
    print_control(
        "обратный знак связи",
        macro_fixture(MacroCase::Reverse),
        setup,
    )?;
    print_control(
        "поздняя метка t=195: не была известна при as_of=181",
        macro_fixture(MacroCase::LateLabel),
        late_label_plan(),
    )?;
    print_control(
        "первый подход к EMA не удерживается, повторный удерживается",
        ema_rejected_fixture()?,
        ema_rejected_plan(),
    )?;
    print_control(
        "короткий ряд, недостаточно наблюдений",
        ema_short_dataset(&observe(&ema_short_rows()))?,
        setup,
    )?;
    Ok(())
}

fn print_fold(index: usize, result: &FoldReport) {
    let fold = result.fold;
    println!(
        "\nФолд {index} {} | train=[{},{}) cal=[{},{}) test=[{},{})",
        status(result.status),
        fold.train_from,
        fold.calibrate_from,
        fold.calibrate_from,
        fold.test_from,
        fold.test_from,
        fold.test_until
    );
    println!(
        "  N train/cal/test={}/{}/{} | purged={} | pending_test={}",
        result.train, result.calibration, result.test, result.purged, result.pending_test
    );
    let (Some(baseline), Some(candidate), Some(weight)) = (
        &result.baseline,
        &result.candidate,
        result.calibration_weight,
    ) else {
        println!("  Недостаточно сведений для held-out метрик.");
        return;
    };
    println!("  На test      N      Brier   log loss");
    for (label, metric) in [("baseline", baseline), ("candidate", candidate)] {
        println!(
            "  {label:<10} {:>4}   {:>8.5}   {:>8.5}",
            metric.n, metric.brier, metric.log_loss
        );
    }
    println!("  Вес калибровки: {weight:.2}");
    println!("  Candidate    бин    N    среднее p    факт. доля");
    for (class, bins) in ["DOWN", "FLAT", "UP"]
        .into_iter()
        .zip(&candidate.reliability)
    {
        for (i, bin) in bins.iter().enumerate().filter(|(_, bin)| bin.count > 0) {
            println!(
                "  {class:<9} {:>5} {:>4}      {:>7.4}      {:>7.4}",
                i, bin.count, bin.mean_probability, bin.observed_frequency
            );
        }
    }
}

fn print_control(label: &str, data: Dataset, setup: Plan<'_>) -> Result<(), Error> {
    let report = walk_forward(&data, setup)?;
    let pending = report
        .folds
        .iter()
        .map(|fold| fold.pending_test)
        .sum::<usize>();
    let model = if report.model.is_some() {
        "есть"
    } else {
        "нет"
    };
    println!(
        "  {} | {} | {} | N={} as_of={} pending_test={pending} модель={model}: {label}",
        report.scope.definition.id(),
        report.dataset_revision,
        status(report.status),
        data.examples.len(),
        report.as_of
    );
    Ok(())
}

fn status(status: Status) -> &'static str {
    match status {
        Status::Insufficient => "INSUFFICIENT",
        Status::Tested => "TESTED",
        Status::Supported => "SUPPORTED",
        Status::Rejected => "REJECTED",
    }
}
