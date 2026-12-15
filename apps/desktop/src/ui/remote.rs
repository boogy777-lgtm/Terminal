//! Read-only native dashboard. Navigation never loads or writes a local workspace.
use super::{
    ACCENT, BG, DOWN, GOLD, HOVER, LINE, MUTED, PANEL, TEXT, button, label, launch, numeric,
};
use gpui::{Context, Div, FontWeight, Task, Window, canvas, div, fill, prelude::*, px, rgb};
use gpui_kit::component::{button::ButtonVariants, h_flex, v_flex};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_application::{
    navigation::{Id, View},
    snapshot::{Quality, Snapshot},
};
use terminal_desktop::remote::{
    Delivery, Failure, Monitor, Publication, Reader, Resync, UiClient, UiWaiter, VIEWS, view_name,
};

const TITLE: &str = "Terminal  ·  Снимок демона  /  Только чтение";
const POLL: Duration = Duration::from_secs(1);
const UI_SMOKE_TIMEOUT: Duration = Duration::from_secs(15);
type Receipt = Rc<Cell<Option<serde_json::Value>>>;

pub enum Mode {
    Live,
    SnapshotSmoke,
    UiSmoke,
}

pub fn run(mode: Mode) -> Result<(), Box<dyn std::error::Error>> {
    let reader = Reader::from_env()?;
    let painted = Receipt::default();
    let receipt = painted.clone();
    match mode {
        Mode::Live => {
            let ui = UiClient::from_env(&reader)?;
            return launch(TITLE, false, move |_, cx| {
                cx.new(|cx| Dashboard::poll(reader, ui, None, cx))
            });
        }
        Mode::SnapshotSmoke => {
            // Freeze the original one-shot smoke; never consume a navigation request.
            let publication = std::thread::spawn(move || reader.fetch())
                .join()
                .map_err(|_| "Remote worker stopped")??;
            launch(TITLE, true, move |_, cx| {
                cx.new(|_| Dashboard {
                    monitor: Monitor {
                        last: Some(publication),
                        ..Default::default()
                    },
                    receipt: Some(receipt),
                    ..Default::default()
                })
            })?;
        }
        Mode::UiSmoke => {
            let ui = UiClient::from_env(&reader)?.ok_or(Failure::UiConfig)?;
            launch(TITLE, false, move |_, cx| {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(UI_SMOKE_TIMEOUT).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
                cx.new(|cx| Dashboard::poll(reader, Some(ui), Some(receipt), cx))
            })?;
        }
    }
    let receipt = painted
        .take()
        .ok_or("Requested remote view was not painted")?;
    // Both IDs originate outside this process. Do not echo a credential even
    // if a peer used it as an otherwise well-formed identifier.
    for name in ["TERMINAL_READ_TOKEN", "TERMINAL_UI_CLIENT_TOKEN"] {
        if let Ok(secret) = std::env::var(name)
            && secret.len() >= 32
            && ["request_id", "snapshot_id"]
                .into_iter()
                .any(|key| receipt[key].as_str().is_some_and(|id| id.contains(&secret)))
        {
            return Err("Invalid remote receipt identity".into());
        }
    }
    println!("{receipt}");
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

enum Link {
    Connecting,
    Ready,
    Busy,
    Disconnected,
}

struct Navigation {
    _client: UiClient,
    _task: Task<()>,
    link: Link,
    view: View,
    request_id: Option<Id>,
}

#[derive(Default)]
struct Dashboard {
    monitor: Monitor,
    receipt: Option<Receipt>,
    _poll: Option<Poll>,
    navigation: Option<Navigation>,
}

impl Dashboard {
    fn poll(
        reader: Reader,
        ui: Option<UiClient>,
        receipt: Option<Receipt>,
        cx: &mut Context<Self>,
    ) -> Self {
        let reader = Arc::new(reader);
        let task = Self::observe(
            reader.clone(),
            Reader::fetch,
            |this, result| {
                this.monitor.accept(result);
                Some(POLL)
            },
            cx,
        );
        let navigation = ui.map(|client| Navigation {
            _task: Self::observe(client.waiter(), UiWaiter::wait, Self::receive, cx),
            _client: client,
            link: Link::Connecting,
            view: View::Summary,
            request_id: None,
        });
        Self {
            monitor: Monitor::default(),
            receipt,
            _poll: Some(Poll {
                reader,
                _task: task,
            }),
            navigation,
        }
    }

    // Independent tasks, sockets and cancellation owners. Neither loop queues
    // another request until the UI thread has applied the previous result.
    fn observe<C: Send + Sync + 'static, T: Send + 'static>(
        client: Arc<C>,
        request: fn(&C) -> Result<T, Failure>,
        apply: fn(&mut Self, Result<T, Failure>) -> Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |view, cx| {
            loop {
                let worker = client.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { request(&worker) })
                    .await;
                let Ok(Some(delay)) = view.update(cx, |this, cx| {
                    let delay = apply(this, result);
                    cx.notify();
                    delay
                }) else {
                    break;
                };
                cx.background_executor().timer(delay).await;
            }
        })
    }

    fn receive(&mut self, result: Result<Delivery, Failure>) -> Option<Duration> {
        let nav = self.navigation.as_mut()?;
        match result {
            Ok(Delivery::Open { view, request_id }) => {
                nav.link = Link::Ready;
                nav.view = view;
                nav.request_id = Some(request_id);
                if self.receipt.is_some() {
                    return None; // Smoke waits for this exact selection to paint.
                }
            }
            Ok(Delivery::Idle) => nav.link = Link::Ready,
            Ok(Delivery::Busy) => {
                nav.link = Link::Busy;
                return Some(Duration::from_secs(2));
            }
            Err(_) => {
                nav.link = Link::Disconnected;
                return Some(POLL);
            }
        }
        Some(Duration::from_millis(50))
    }

    fn status(&self) -> impl IntoElement {
        let (state, color) = match (self.monitor.error, &self.monitor.last) {
            (Some(err), _) => (err.to_string(), DOWN),
            (_, Some(_)) => ("Демон на связи".to_string(), ACCENT),
            _ => ("Подключение…".to_string(), MUTED),
        };
        let stripe = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, rgb(color)));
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

    fn tabs(nav: &Navigation, cx: &mut Context<Self>) -> Div {
        let (state, color) = match nav.link {
            Link::Connecting => ("Навигация · подключение…", MUTED),
            Link::Ready => ("Навигация подключена", ACCENT),
            Link::Busy => ("Навигация · клиент уже подключён", GOLD),
            Link::Disconnected => ("Навигация недоступна", DOWN),
        };
        h_flex()
            .flex_shrink_0()
            .px_5()
            .pt_3()
            .gap_2()
            .children(VIEWS.map(|view| {
                let title = match view {
                    View::Summary => "Обзор",
                    View::Indicators => "Индикаторы",
                    View::Source => "Источник",
                };
                let tab = button(view_name(view), title);
                (if nav.view == view { tab.primary() } else { tab }).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(nav) = &mut this.navigation {
                            nav.view = view;
                            nav.request_id = None;
                            cx.notify();
                        }
                    },
                ))
            }))
            .child(div().flex_1())
            .child(label(state, color, 13.))
    }

    // This canvas belongs to the selected card layout, not the status bar.
    // Neither receiving OPEN nor rendering the initial summary is a receipt.
    fn marker(&self, p: &Publication, view: View) -> Option<gpui::Canvas<()>> {
        let receipt = self.receipt.clone()?;
        let mut marker = serde_json::json!({
            "snapshot_id": p.id,
            "seq": p.snapshot.seq.to_string(),
            "config_revision": p.snapshot.config_revision.to_string()
        });
        if let Some(nav) = &self.navigation {
            marker["request_id"] = nav.request_id.as_ref()?.as_str().into();
            marker["view"] = view_name(view).into();
        }
        let quit = self.navigation.is_some();
        Some(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                        window.paint_quad(fill(bounds, rgb(ACCENT)));
                        receipt.set(Some(marker));
                        if quit {
                            window.on_next_frame(|_, cx| cx.quit());
                        }
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .w(px(4.))
            .h(px(23.)),
        )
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
        let origin = card("Источник")
            .child(line("Пространство", b.namespace.clone()))
            .child(line("Экземпляр", b.instance.clone()))
            .child(field("Серия", "series", b.series.clone()));
        let view = self
            .navigation
            .as_ref()
            .map_or(View::Summary, |nav| nav.view);
        let column = || v_flex().flex_1().min_w_0().gap_4();
        let cards = div().relative().flex().gap_4().flex_shrink_0();
        let cards = match view {
            View::Summary => cards
                .child(column().child(studies).child(indicators))
                .child(column().child(cursor).child(origin)),
            View::Indicators => cards
                .child(column().child(studies))
                .child(column().child(indicators)),
            View::Source => cards
                .child(column().child(origin))
                .child(column().child(cursor)),
        };
        v_flex().id(("remote-body", view as usize)).flex_1().min_h_0().overflow_y_scroll().p_5().gap_4()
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
            .child(cards.children(self.marker(publication, view)))
            .child(field("Идентификатор снимка", "snapshot-id", publication.id.clone()))
    }
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .children(self.navigation.as_ref().map(|nav| Self::tabs(nav, cx)))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_never_clears_stale_data_or_resets_the_view_on_link_loss() {
        let reader = Reader::new("http://127.0.0.1:1", "r".repeat(32)).unwrap();
        let mut dashboard = Dashboard {
            navigation: Some(Navigation {
                _client: UiClient::new(&reader, "owner".into(), "gui".into(), "u".repeat(32))
                    .unwrap(),
                _task: Task::ready(()),
                link: Link::Connecting,
                view: View::Summary,
                request_id: None,
            }),
            ..Default::default()
        };
        dashboard.monitor.accept(Err(Failure::Offline));
        dashboard.receive(Ok(Delivery::Open {
            view: View::Source,
            request_id: Id::new("open.1".into()).unwrap(),
        }));
        assert!(dashboard.receive(Ok(Delivery::Busy)).unwrap() >= POLL);
        dashboard.receive(Err(Failure::Unauthorized));
        let nav = dashboard.navigation.as_ref().unwrap();
        assert!(matches!(nav.link, Link::Disconnected));
        assert_eq!(nav.view, View::Source);
        assert_eq!(dashboard.monitor.error, Some(Failure::Offline));
    }
}
