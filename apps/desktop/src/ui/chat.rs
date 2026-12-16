//! Standalone, read-only view of a projected chat stream.
use super::{ACCENT, BG, DOWN, HOVER, LINE, MUTED, PANEL, TEXT, launch};
use crate::chat::{Frame, Role, stdin_reader};
use async_channel::{Receiver, Sender, bounded};
use gpui::{
    Context, FontWeight, ScrollHandle, Task, Window, canvas, div, fill, prelude::*, px, rgb,
};
use gpui_kit::component::{h_flex, v_flex};
use std::{
    cell::Cell,
    collections::VecDeque,
    io::{self, Write},
    rc::Rc,
    time::Duration,
};

const CAPACITY: usize = 16;
const RETAINED: usize = 128;
const TIMEOUT: Duration = Duration::from_secs(120);

fn receipt_writer() -> (Sender<String>, Receiver<bool>) {
    let (sender, receiver) = bounded::<String>(1);
    let (ack, flushed) = bounded(1);
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        while let Ok(receipt) = receiver.recv_blocking() {
            let ok = writeln!(out, "{receipt}")
                .and_then(|()| out.flush())
                .is_ok();
            if ack.send_blocking(ok).is_err() || !ok {
                break;
            }
        }
    });
    (sender, flushed)
}

pub fn run(smoke: bool) -> Result<(), Box<dyn std::error::Error>> {
    let (sender, receiver) = bounded(CAPACITY);
    std::thread::spawn(move || stdin_reader(sender));
    let passed = Rc::new(Cell::new(false));
    let result = passed.clone();
    launch(
        "Terminal  ·  Чат  /  Только чтение",
        false,
        move |_, cx| {
            if smoke {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(TIMEOUT).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
            cx.new(|cx| Transcript::new(receiver, smoke, result, cx))
        },
    )?;
    if smoke && !passed.get() {
        return Err("Chat smoke failed or timed out".into());
    }
    Ok(())
}

struct Transcript {
    frames: VecDeque<Frame>,
    scroll: ScrollHandle,
    paint: Option<Paint>,
    terminal: Option<bool>,
    _task: Task<()>,
}

enum Paint {
    Frame(Sender<()>),
    Terminal(Sender<()>),
}

fn marker(painted: Sender<()>, color: u32) -> gpui::Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            if bounds.size.width > px(0.)
                && bounds.size.height > px(0.)
                && bounds.intersects(&window.content_mask().bounds)
            {
                window.paint_quad(fill(bounds, rgb(color)));
                if painted.try_send(()).is_ok() {
                    painted.close();
                }
            }
        },
    )
}

impl Transcript {
    fn new(
        receiver: Receiver<Result<Option<Frame>, &'static str>>,
        smoke: bool,
        success: Rc<Cell<bool>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.spawn(async move |view, cx| {
            let writer = smoke.then(receipt_writer);
            let ok = loop {
                let frame = match receiver.recv().await {
                    Ok(Ok(Some(frame))) => frame,
                    Ok(Ok(None)) => break true,
                    Ok(Err(_)) | Err(_) => break false,
                };
                let receipt = writer.as_ref().map(|(sender, ack)| {
                    let receipt = serde_json::json!({
                        "seq": frame.seq, "role": frame.role.name(), "digest": frame.digest()
                    })
                    .to_string();
                    (sender, ack, receipt)
                });
                let (painted, visible) = bounded(1);
                if view
                    .update(cx, |this, cx| {
                        if this.frames.len() == RETAINED {
                            this.frames.pop_front();
                        }
                        this.frames.push_back(frame);
                        this.scroll.scroll_to_bottom();
                        this.paint = Some(Paint::Frame(painted));
                        cx.notify();
                    })
                    .is_err()
                    || visible.recv().await.is_err()
                {
                    return;
                }
                if let Some((sender, ack, receipt)) = receipt
                    && (sender.send(receipt).await.is_err()
                        || !matches!(ack.recv().await, Ok(true)))
                {
                    break false;
                }
            };
            let (painted, visible) = bounded(1);
            if view
                .update(cx, |this, cx| {
                    this.terminal = Some(ok);
                    this.paint = Some(Paint::Terminal(painted));
                    cx.notify();
                })
                .is_err()
                || visible.recv().await.is_err()
            {
                return;
            }
            if smoke {
                success.set(ok);
                cx.update(|cx| cx.quit());
            }
        });
        Self {
            frames: VecDeque::new(),
            scroll: ScrollHandle::default(),
            paint: None,
            terminal: None,
            _task: task,
        }
    }
}

impl Render for Transcript {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut content = v_flex().gap_3().w_full();
        for (index, frame) in self.frames.iter().enumerate() {
            let (title, color) = match frame.role {
                Role::User => ("Вы", ACCENT),
                Role::Assistant => ("Ассистент", TEXT),
                Role::Status => ("Состояние", MUTED),
            };
            let text = if frame.role == Role::Status {
                match frame.text.as_str() {
                    "completed" => "Завершено",
                    "failed" => "Ошибка",
                    "interrupted" => "Прервано",
                    _ => unreachable!("validated status"),
                }
                .to_owned()
            } else {
                frame.text.clone()
            };
            let mut card = v_flex()
                .w_full()
                .p_4()
                .gap_2()
                .rounded_md()
                .bg(rgb(HOVER))
                .child(
                    div()
                        .text_color(rgb(color))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(div().text_color(rgb(TEXT)).child(text));
            if let Some(Paint::Frame(painted)) = &self.paint
                && index + 1 == self.frames.len()
            {
                card = card.child(marker(painted.clone(), ACCENT).w_full().h(px(1.)));
            }
            content = content.child(card);
        }
        let (status, color) = match self.terminal {
            Some(true) => ("Поток завершён", MUTED),
            Some(false) => ("Ошибка потока", DOWN),
            None => ("Ожидание сообщений", MUTED),
        };
        let status_marker = match &self.paint {
            Some(Paint::Terminal(painted)) => {
                Some(marker(painted.clone(), color).w(px(3.)).h(px(16.)))
            }
            _ => None,
        };
        v_flex()
            .size_full()
            .bg(rgb(BG))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(62.))
                    .px_5()
                    .gap_3()
                    .bg(rgb(PANEL))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(div().text_size(px(20.)).text_color(rgb(TEXT)).child("Чат"))
                    .child(div().text_color(rgb(ACCENT)).child("Только чтение"))
                    .child(div().flex_1())
                    .children(status_marker)
                    .child(div().text_color(rgb(color)).child(status)),
            )
            .child(
                div()
                    .id("chat-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_5()
                    .child(content),
            )
    }
}
