//! Read-only native dashboard. No workspace, charts, fixtures or local engine.
use super::{ACCENT, BG, DOWN, GOLD, HOVER, LINE, MUTED, PANEL, TEXT, label, launch, numeric};
use gpui::{Context, Div, FontWeight, Task, Window, canvas, div, fill, prelude::*, px, rgb};
use gpui_kit::component::{h_flex, v_flex};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_application::snapshot::{Quality, Snapshot};
use terminal_desktop::remote::{Monitor, Publication, Reader, Resync};

const TITLE: &str = "Terminal  ·  Снимок демона  /  Только чтение";
const POLL: Duration = Duration::from_secs(1);
type Receipt = Rc<Cell<Option<serde_json::Value>>>;

pub fn run(smoke: bool) -> Result<(), Box<dyn std::error::Error>> {
    let reader = Reader::from_env()?;
    if !smoke {
        return launch(TITLE, false, move |_, cx| {
            cx.new(|cx| Dashboard::poll(reader, cx))
        });
    }

    // Prime the hidden window off the UI thread, then require a genuine GPUI
    // paint before reporting success. No second poll can advance this receipt.
    let publication = std::thread::spawn(move || reader.fetch())
        .join()
        .map_err(|_| "Remote worker stopped")??;
    let painted = Receipt::default();
    let receipt = painted.clone();
    launch(TITLE, true, move |_, cx| {
        cx.new(|_| Dashboard {
            monitor: Monitor {
                last: Some(publication),
                ..Default::default()
            },
            receipt: Some(receipt),
            _poll: None,
        })
    })?;
    println!(
        "{}",
        painted.take().ok_or("Remote snapshot was not painted")?
    );
    Ok(())
}

struct Poll {
    reader: Arc<Reader>,
    _task: Task<()>,
}

impl Drop for Poll {
    fn drop(&mut self) {
        self.reader.cancel();
    }
}

struct Dashboard {
    monitor: Monitor,
    receipt: Option<Receipt>,
    _poll: Option<Poll>,
}

impl Dashboard {
    fn poll(reader: Reader, cx: &mut Context<Self>) -> Self {
        let reader = Arc::new(reader);
        let client = reader.clone();
        let task = cx.spawn(async move |view, cx| {
            loop {
                let request = client.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { request.fetch() })
                    .await;
                let update = view.update(cx, |this, cx| {
                    this.monitor.accept(result);
                    cx.notify();
                });
                if update.is_err() {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        Self {
            monitor: Monitor::default(),
            receipt: None,
            _poll: Some(Poll {
                reader,
                _task: task,
            }),
        }
    }

    fn status(&self) -> impl IntoElement {
        let (state, color) = match (self.monitor.error, &self.monitor.last) {
            (Some(err), _) => (err.to_string(), DOWN),
            (_, Some(_)) => ("Демон на связи".to_string(), ACCENT),
            _ => ("Подключение…".to_string(), MUTED),
        };
        let receipt = self.receipt.clone();
        let marker = self
            .monitor
            .last
            .as_ref()
            .filter(|_| receipt.is_some())
            .map(|p| {
                serde_json::json!({
                    "snapshot_id": p.id,
                    "seq": p.snapshot.seq.to_string(),
                    "config_revision": p.snapshot.config_revision.to_string()
                })
            });
        let stripe = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, rgb(color)));
                if let Some(receipt) = receipt {
                    receipt.set(marker);
                }
            },
        )
        .w(px(4.))
        .h(px(23.));
        h_flex()
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE))
            .h(px(62.))
            .px_5()
            .gap_3()
            .child(stripe)
            .child(label("Terminal", TEXT, 20.).font_weight(FontWeight::SEMIBOLD))
            .child(
                label("СНИМОК ДЕМОНА", ACCENT, 12.)
                    .px_2()
                    .py_1()
                    .bg(rgb(HOVER))
                    .rounded_md(),
            )
            .child(label("Только чтение", MUTED, 13.))
            .child(div().flex_1())
            .child(label(state, color, 14.))
    }

    fn content(&self, publication: &Publication) -> impl IntoElement {
        let s = &publication.snapshot;
        let b = &s.binding;
        let quality = match s.quality {
            Quality::Demo => "ДЕМО · синтетические данные",
            Quality::Historical => "ИСТОРИЯ",
            Quality::Reconstructed => "РЕКОНСТРУКЦИЯ",
        };
        let sync = match self.monitor.resync {
            None => "Полный снимок",
            Some(Resync::Reconnected) => "Полная синхронизация после обрыва",
            Some(Resync::Sequence) => "Полная синхронизация · разрыв seq",
            Some(Resync::Revision) => "Полная синхронизация · новая ревизия",
            Some(Resync::Binding) => "Полная синхронизация · другая серия",
        };
        let age = publication.received.elapsed().as_secs();
        let mut studies = card("Экспоненциальные средние");
        for &(period, value) in &s.ema {
            let reading = value.map(scaled).unwrap_or_else(|| "—  прогрев".into());
            studies = studies.child(line(format!("EMA {period}"), reading));
        }
        let indicators = card("Индикаторы")
            .child(line("ATR", s.atr.map(scaled).unwrap_or_else(|| "—".into())))
            .child(line(
                "RSI",
                s.rsi
                    .map(|x| format!("{x:.4}"))
                    .unwrap_or_else(|| "—".into()),
            ));
        let cursor = card("Публикация")
            .child(line("Последний бар", s.as_of.clone()))
            .child(line("Последовательность · seq", s.seq.to_string()))
            .child(line("Ревизия конфигурации", s.config_revision.to_string()))
            .child(line("Доступен с · Unix, с", s.available_at.to_string()))
            .child(line("Возраст данных", data_age(s)))
            .child(line("С последнего ответа", format!("{age} с")))
            .child(label(sync, ACCENT, 13.).mt_2());
        v_flex().id("remote-body").flex_1().min_h_0().overflow_y_scroll().p_5().gap_4()
            .when(self.monitor.error.is_some(), |v| v.child(
                label("Связь потеряна. Показан последний подтверждённый снимок, не текущие данные.", GOLD, 14.)
                    .p_3().bg(rgb(0x302a22)).rounded_md()
            ))
            .child(h_flex().gap_4().flex_shrink_0().overflow_hidden()
                .child(label(b.instrument.clone(), TEXT, 27.).font_weight(FontWeight::BOLD))
                .child(numeric(b.timeframe.clone(), ACCENT, 18.))
                .child(label("Закрытие", MUTED, 14.))
                .child(numeric(format!("{}.{:04}", s.close / 10_000, s.close % 10_000), TEXT, 25.))
                .child(div().flex_1())
                .child(label(quality, GOLD, 13.)))
            .child(div().flex().gap_4().flex_shrink_0()
                .child(v_flex().flex_1().min_w_0().gap_4().child(studies).child(indicators))
                .child(v_flex().flex_1().min_w_0().gap_4().child(cursor)
                    .child(card("Источник")
                        .child(line("Пространство", b.namespace.clone()))
                        .child(line("Экземпляр", b.instance.clone()))
                        .child(field("Серия", "series", b.series.clone())))))
            .child(field("Идентификатор снимка", "snapshot-id", publication.id.clone()))
    }
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let body = if let Some(last) = &self.monitor.last {
            self.content(last).into_any_element()
        } else {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .child(label("Ожидаем первый подтверждённый снимок", TEXT, 19.))
                .child(label("Локальная аналитика не запускается", MUTED, 14.))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Segoe UI")
            .child(self.status())
            .child(body)
            .child(
                h_flex()
                    .bg(rgb(PANEL))
                    .px_5()
                    .h(px(36.))
                    .flex_shrink_0()
                    .justify_between()
                    .child(label(
                        "API v1  /  Только снимок · история свечей не передаётся",
                        MUTED,
                        12.,
                    ))
                    .child(label("Опрос раз в секунду", MUTED, 12.)),
            )
    }
}

fn card(title: &'static str) -> Div {
    v_flex()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .rounded_lg()
        .p_4()
        .gap_2()
        .child(
            label(title, TEXT, 16.)
                .font_weight(FontWeight::SEMIBOLD)
                .mb_1(),
        )
}

fn line(title: impl Into<gpui::SharedString>, value: String) -> Div {
    h_flex()
        .justify_between()
        .gap_2()
        .overflow_hidden()
        .child(label(title, MUTED, 14.))
        .child(numeric(value, TEXT, 15.))
}

fn field(title: &'static str, id: &'static str, value: String) -> Div {
    v_flex()
        .gap_2()
        .flex_shrink_0()
        .child(label(title, MUTED, 13.))
        .child(
            div()
                .id(id)
                .overflow_x_scroll()
                .child(numeric(value, ACCENT, 14.)),
        )
}

fn scaled(raw: f64) -> String {
    format!("{:.4}", raw / 10_000.)
}

fn data_age(s: &Snapshot) -> String {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return "—".into();
    };
    let seconds = i128::from(now.as_secs()) - i128::from(s.available_at);
    if seconds < 0 {
        return "время в будущем".into();
    }
    match seconds {
        0..60 => format!("{seconds} с"),
        60..3600 => format!("{} мин", seconds / 60),
        3600..86400 => format!("{} ч", seconds / 3600),
        _ => format!("{} дн.", seconds / 86400),
    }
}
