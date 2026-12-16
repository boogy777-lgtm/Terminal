use crate::chart::{self, CandleChart, DOWN, STUDIES, UP, price};
use gpui::{
    App, Bounds, Context, Div, Entity, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, ScrollEvent, SharedString, TitlebarOptions, Window, WindowBounds, WindowOptions,
    canvas, div, prelude::*, px, rgb, size,
};
use gpui_kit::component::{
    Disableable, IconName, Sizable, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    tab::{Tab, TabBar},
    table::{Column, DataTable, TableDelegate, TableEvent, TableState},
    v_flex,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use terminal_application::{Bias, MultiscalePoint, ObservationKind};
use terminal_desktop::{
    BARS, PERIODS, Snapshots, Symbol,
    model::{MAX_TABS, Pane, View, Workspace},
    profile::{self, Profile, Status, Writer},
};

pub mod chat;
pub mod remote;
mod smoke;

const BG: u32 = 0x0d1219;
const PANEL: u32 = 0x141b25;
const LINE: u32 = 0x263344;
const HOVER: u32 = 0x1d2b3a;
const FOCUS: u32 = 0x22394a;
const TEXT: u32 = 0xe1e9f2;
const MUTED: u32 = 0x97a8bb;
const ACCENT: u32 = 0x80cec3;
const GOLD: u32 = 0xe0b779;
const SIDE: f32 = 264.;

fn theme(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        t.font_family = "Segoe UI".into();
        t.font_size = px(14.);
        t.background = rgb(PANEL).into();
        t.foreground = rgb(TEXT).into();
        t.border = rgb(LINE).into();
        t.primary = rgb(ACCENT).into();
        t.primary_foreground = rgb(BG).into();
        t.primary_hover = rgb(0x9bdacf).into();
        t.ring = rgb(ACCENT).into();
        t.secondary = rgb(HOVER).into();
        t.secondary_hover = rgb(FOCUS).into();
        t.secondary_foreground = rgb(TEXT).into();
        t.muted = rgb(LINE).into();
        t.muted_foreground = rgb(MUTED).into();
        t.accent = rgb(HOVER).into();
        t.tab_bar = rgb(PANEL).into();
        t.tab_active = rgb(FOCUS).into();
        t.tab_active_foreground = rgb(ACCENT).into();
        t.tab_foreground = rgb(MUTED).into();
        t.table = rgb(PANEL).into();
        t.table_even = rgb(PANEL).into();
        t.table_head = rgb(HOVER).into();
        t.table_head_foreground = rgb(MUTED).into();
        t.table_active = rgb(FOCUS).into();
        t.table_active_border = rgb(FOCUS).into();
        t.table_hover = rgb(HOVER).into();
        t.table_row_border = rgb(LINE).into();
    });
}

pub fn run(data: Snapshots, smoke_test: bool) -> Result<(), Box<dyn std::error::Error>> {
    let profile = if smoke_test {
        None
    } else {
        profile::default_dir()
            .and_then(|dir| Profile::open(&dir))
            .map(Some)
            .unwrap_or_else(|e| {
                eprintln!("Desktop workspace is read-only: {:?}", e.kind());
                None
            })
    };
    let (ws, store) = profile.unzip();
    let writer = store.as_ref().map(Profile::writer);
    let passed = Rc::new(Cell::new(false));
    let smoke_result = passed.clone();
    launch(
        "Terminal  ·  Демо  /  Дневные свечи",
        false,
        move |window, cx| {
            let view = cx.new(|cx| Desktop::new(ws.unwrap_or_default(), data, writer, window, cx));
            if smoke_test {
                smoke::start(view.clone(), window, cx, smoke_result);
            }
            view
        },
    )?;
    drop(store);
    if smoke_test && !passed.get() {
        return Err("Desktop smoke failed".into());
    }
    Ok(())
}

fn launch<V: Render>(
    title: &'static str,
    hidden: bool,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    let opened = Rc::new(Cell::new(false));
    let success = opened.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let available = cx
                .primary_display()
                .map(|d| d.visible_bounds().size)
                .unwrap_or(size(px(1280.), px(820.)));
            let width = (available.width - px(36.)).clamp(px(900.), px(1410.));
            let height = (available.height - px(64.)).clamp(px(600.), px(920.));
            let bounds = Bounds::centered(None, size(width, height), cx);
            let options = WindowOptions {
                show: !hidden,
                focus: !hidden,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(900.), px(600.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, build);
            cx.spawn(async move |cx| {
                match open.await {
                    Ok(_) => success.set(true),
                    Err(e) => eprintln!("Desktop window failed: {e}"),
                }
                if hidden || !success.get() {
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            if !hidden {
                cx.activate(true);
            }
        });
    if !opened.get() {
        return Err("Desktop window did not open".into());
    }
    Ok(())
}

fn label(text: impl Into<SharedString>, color: u32, font_size: f32) -> Div {
    div()
        .text_size(px(font_size))
        .text_color(rgb(color))
        .whitespace_nowrap()
        .child(text.into())
}

fn numeric(text: impl Into<SharedString>, color: u32, font_size: f32) -> Div {
    label(text, color, font_size).font_family("Consolas")
}

fn spread_text(ema: &[Option<f64>]) -> String {
    use terminal_runtime::widgets::{self, SPREAD};

    let value = widgets::ema_spread(&PERIODS, ema)
        .map(price)
        .unwrap_or_else(|| "—".into());
    format!(
        "{} {}/{}  {value} ₽",
        SPREAD.title, SPREAD.overlays[0], SPREAD.overlays[1]
    )
}

fn button(id: &'static str, text: &'static str) -> Button {
    Button::new(id).ghost().small().compact().label(text)
}

fn icon(id: &'static str, name: IconName, hint: &'static str) -> Button {
    Button::new(id).ghost().small().icon(name).tooltip(hint)
}

fn change(point: &MultiscalePoint) -> (String, u32) {
    match point.change_pct {
        Some(percent) => (
            format!("{percent:+.2}%"),
            if percent < 0. { DOWN } else { UP },
        ),
        None => ("—".into(), MUTED),
    }
}

struct Watchlist {
    symbols: Vec<Symbol>,
    data: Rc<Snapshots>,
}

impl TableDelegate for Watchlist {
    fn columns_count(&self, _: &App) -> usize {
        3
    }
    fn rows_count(&self, _: &App) -> usize {
        self.symbols.len()
    }
    fn column(&self, col: usize, _: &App) -> Column {
        match col {
            0 => Column::new("ticker", "Тикер").width(78.),
            1 => Column::new("price", "Цена, ₽").width(82.).text_right(),
            _ => Column::new("delta", "За день").width(91.).text_right(),
        }
        .resizable(false)
        .movable(false)
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let symbol = self.symbols[row];
        let point = self.data.get(symbol).series.points.last().unwrap();
        match col {
            0 => label(symbol.ticker(), TEXT, 13.).font_weight(FontWeight::SEMIBOLD),
            1 => numeric(price(self.data.snapshot(symbol).close as f64), TEXT, 13.),
            _ => {
                let (text, color) = change(point);
                numeric(text, color, 13.)
            }
        }
    }
}

struct Desktop {
    data: Rc<Snapshots>,
    ws: Workspace,
    writer: Option<Writer>,
    table: Entity<TableState<Watchlist>>,
    settings: bool,
    name: Entity<InputState>,
    invalid_name: bool,
    bounds: [Rc<Cell<Bounds<Pixels>>>; 2],
    charts: [Rc<RefCell<chart::Cache>>; 2],
    paint_probe: Option<smoke::PaintedCharts>,
    spread_probe: Option<Rc<RefCell<Option<String>>>>,
    dragging: Option<(Pane, f32, View)>,
}

impl Desktop {
    fn new(
        ws: Workspace,
        data: Snapshots,
        writer: Option<Writer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let data = Rc::new(data);
        let watch = Watchlist {
            symbols: ws.watch().to_vec(),
            data: data.clone(),
        };
        let table = cx.new(|cx| TableState::new(watch, window, cx));
        cx.subscribe(&table, |this, _, event, cx| {
            if let TableEvent::SelectRow(row) = *event
                && let Some(&symbol) = this.ws.watch().get(row)
                && symbol != this.ws.tab().symbol()
            {
                this.ws.tab_mut().select(symbol);
                this.save(cx);
            }
        })
        .detach();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(ws.tab().name.clone()));
        let this = Self {
            data,
            ws,
            writer,
            table,
            settings: false,
            name,
            invalid_name: false,
            bounds: Default::default(),
            charts: Default::default(),
            paint_probe: None,
            spread_probe: None,
            dragging: None,
        };
        this.sync_watch(cx);
        this
    }

    fn sync_watch(&self, cx: &mut Context<Self>) {
        let symbols = self.ws.watch();
        let selected = symbols
            .iter()
            .position(|&s| s == self.ws.tab().symbol())
            .unwrap();
        self.table.update(cx, |table, cx| {
            if table.delegate().symbols != symbols {
                table.delegate_mut().symbols = symbols.to_vec();
                table.refresh(cx);
            }
            if table.selected_row() != Some(selected) {
                table.set_selected_row(selected, cx);
            }
        });
    }

    fn save(&self, cx: &mut Context<Self>) {
        if let Some(writer) = &self.writer {
            writer.submit(&self.ws);
        }
        cx.notify();
    }

    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace),
    ) {
        f(&mut self.ws);
        self.dragging = None;
        self.invalid_name = false;
        self.name.update(cx, |name, cx| {
            name.set_value(self.ws.tab().name.clone(), window, cx)
        });
        self.sync_watch(cx);
        self.save(cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = TabBar::new("tabs")
            .underline()
            .small()
            .menu(true)
            .children(
                self.ws
                    .tabs()
                    .iter()
                    .map(|t| Tab::new().label(t.name.clone())),
            )
            .selected_index(self.ws.active())
            .on_click(
                cx.listener(|this, ix, window, cx| this.edit(window, cx, |ws| ws.activate(*ix))),
            );
        let logo = h_flex().gap_1().children(
            [12., 22., 16.].map(|h| div().w(px(4.)).h(px(h)).rounded_sm().bg(rgb(ACCENT))),
        );
        h_flex()
            .h(px(50.))
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE))
            .px_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .w(px(SIDE - 20.))
                    .flex_shrink_0()
                    .child(logo)
                    .child(label("Terminal", TEXT, 19.).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        label("ДЕМО", GOLD, 11.)
                            .bg(rgb(0x332c23))
                            .rounded_md()
                            .px_2()
                            .py_1(),
                    ),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().child(tabs))
            .child(
                icon("new-tab", IconName::Plus, "Новая вкладка")
                    .disabled(self.ws.tabs().len() >= MAX_TABS)
                    .on_click(cx.listener(|this, _, w, cx| this.edit(w, cx, |ws| ws.add(false)))),
            )
            .child(
                Button::new("settings")
                    .small()
                    .ghost()
                    .icon(IconName::Settings)
                    .label(if self.settings {
                        "К списку"
                    } else {
                        "Настройки"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings = !this.settings;
                        cx.notify();
                    })),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.ws.tab().symbol();
        let daily = self.data.get(current);
        let mut journal = v_flex()
            .id("journal")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if let Some(brief) = &daily.brief {
            for (i, event) in brief.events.iter().enumerate() {
                let (title, color) = match event.kind {
                    ObservationKind::CrossUp => ("Выше EMA 21", UP),
                    ObservationKind::CrossDown => ("Ниже EMA 21", DOWN),
                    ObservationKind::BreakHigh => ("Новый максимум", UP),
                    ObservationKind::BreakLow => ("Новый минимум", DOWN),
                    ObservationKind::Volume => ("Всплеск объёма", GOLD),
                };
                let index = event.index;
                let bar = &daily.series.points[index].bar.bar;
                let reference = if event.kind == ObservationKind::Volume {
                    format!("×{:.2}", event.reference)
                } else {
                    format!("{} ₽", price(event.reference))
                };
                let active = self.ws.tab().view(Pane::Fast).cursor == Some(index);
                journal = journal.child(
                    h_flex()
                        .id(("event", i))
                        .px_3()
                        .py_2()
                        .gap_2()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .when(active, |v| v.bg(rgb(FOCUS)))
                        .hover(|v| v.bg(rgb(HOVER)))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(label(title, TEXT, 13.))
                                .child(numeric(bar.date.clone(), MUTED, 11.)),
                        )
                        .child(div().flex_1())
                        .child(numeric(reference, color, 12.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ws.tab_mut().view_mut(Pane::Fast).reveal(index);
                            this.save(cx);
                        })),
                );
            }
        }
        if daily.brief.as_ref().is_none_or(|b| b.events.is_empty()) {
            journal = journal.child(label("Нет событий за 20 дней", MUTED, 12.).p_3());
        }
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(44.))
                    .flex_shrink_0()
                    .px_3()
                    .justify_between()
                    .child(label("Наблюдение", TEXT, 15.).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        icon("watch-edit", IconName::Settings2, "Состав списка").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.settings = true;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .h(px(35. + self.ws.watch().len() as f32 * 33.))
                    .flex_shrink_0()
                    .child(
                        DataTable::new(&self.table)
                            .small()
                            .bordered(false)
                            .header_row_height(px(29.)),
                    ),
            )
            .child(
                h_flex()
                    .h(px(46.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .px_3()
                    .justify_between()
                    .child(label("Журнал", TEXT, 15.).font_weight(FontWeight::SEMIBOLD))
                    .child(label(format!("{}  ·  20 Д", current.ticker()), MUTED, 11.)),
            )
            .child(journal)
    }

    fn settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.ws.tab();
        let mut controls =
            v_flex()
                .id("options")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .gap_3()
                .child(label("Вкладка", TEXT, 15.).font_weight(FontWeight::SEMIBOLD))
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(Input::new(&self.name).small()),
                        )
                        .child(icon("rename", IconName::Check, "Применить имя").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.invalid_name = !this.ws.rename(&this.name.read(cx).value());
                                this.save(cx);
                            }),
                        )),
                )
                .when(self.invalid_name, |v| {
                    v.child(label("Нужно от 1 до 24 символов", DOWN, 12.))
                })
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            icon("left", IconName::ChevronLeft, "Переместить влево")
                                .disabled(self.ws.active() == 0)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.edit(w, cx, |ws| ws.move_tab(-1))
                                })),
                        )
                        .child(
                            icon("right", IconName::ChevronRight, "Переместить вправо")
                                .disabled(self.ws.active() + 1 == self.ws.tabs().len())
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.edit(w, cx, |ws| ws.move_tab(1))
                                })),
                        )
                        .child(
                            button("clone", "Копия")
                                .icon(IconName::Copy)
                                .disabled(self.ws.tabs().len() >= MAX_TABS)
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.edit(w, cx, |ws| ws.add(true))
                                })),
                        )
                        .child(
                            button("close", "Закрыть")
                                .disabled(self.ws.tabs().len() == 1)
                                .on_click(
                                    cx.listener(|this, _, w, cx| {
                                        this.edit(w, cx, Workspace::close)
                                    }),
                                ),
                        ),
                )
                .child(label("Графики", TEXT, 15.).font_weight(FontWeight::SEMIBOLD));
        type Toggle = fn(&mut terminal_desktop::model::Tab) -> &mut bool;
        let options: [(&str, bool, Toggle); 5] = [
            ("Рядом по горизонтали", tab.columns, |t| {
                &mut t.columns
            }),
            ("Линии EMA", tab.ema, |t| &mut t.ema),
            ("Сетка", tab.grid, |t| &mut t.grid),
            ("Метки событий", tab.events, |t| &mut t.events),
            ("Объём на втором", tab.volume, |t| {
                &mut t.volume
            }),
        ];
        for (i, (text, value, field)) in options.into_iter().enumerate() {
            controls = controls.child(
                h_flex()
                    .justify_between()
                    .flex_shrink_0()
                    .child(label(text, TEXT, 13.))
                    .child(Switch::new(("toggle", i)).small().checked(value).on_change(
                        cx.listener(move |this, value, _, cx| {
                            *field(this.ws.tab_mut()) = *value;
                            this.save(cx);
                        }),
                    )),
            );
        }
        controls =
            controls.child(label("Список наблюдения", TEXT, 15.).font_weight(FontWeight::SEMIBOLD));
        for (i, symbol) in Symbol::ALL.into_iter().enumerate() {
            let checked = self.ws.watch().contains(&symbol);
            controls = controls.child(
                h_flex()
                    .justify_between()
                    .flex_shrink_0()
                    .child(label(
                        format!("{}   {}", symbol.ticker(), symbol.identity().1),
                        MUTED,
                        13.,
                    ))
                    .child(
                        Switch::new(("symbol", i))
                            .small()
                            .checked(checked)
                            .disabled(checked && self.ws.watch().len() == 1)
                            .on_change(cx.listener(move |this, _, _, cx| {
                                this.ws.toggle_symbol(symbol);
                                this.sync_watch(cx);
                                this.save(cx);
                            })),
                    ),
            );
        }
        controls
    }

    fn instrument(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let symbol = self.ws.tab().symbol();
        let quote = self.data.snapshot(symbol);
        let daily = self.data.get(symbol);
        let point = daily.series.points.last().unwrap();
        let (delta, color) = change(point);
        let status = match daily.brief.as_ref().map(|b| b.bias) {
            Some(Bias::Up) => "Рост",
            Some(Bias::Down) => "Снижение",
            Some(Bias::Mixed) => "Смешанная динамика",
            None => "Прогрев",
        };
        let view = self.ws.tab().view(Pane::Fast);
        h_flex()
            .h(px(53.))
            .flex_shrink_0()
            .px_2()
            .gap_3()
            .child(label(symbol.ticker(), TEXT, 21.).font_weight(FontWeight::BOLD))
            .when(!narrow, |v| v.child(label(symbol.identity().1, MUTED, 14.)))
            .child(numeric(
                format!("{} ₽", price(quote.close as f64)),
                TEXT,
                19.,
            ))
            .child(numeric(delta, color, 14.))
            .when(!narrow, |v| v.child(label(status, MUTED, 12.)))
            .when(!narrow, |v| {
                let rsi = quote
                    .rsi
                    .map(|n| format!("{n:.1}"))
                    .unwrap_or_else(|| "—".into());
                v.child(numeric(format!("RSI {rsi}"), ACCENT, 12.))
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_1()
                    .children([30, 60, 120, BARS].into_iter().map(|n| {
                        let active = view.range() == (BARS - n..BARS);
                        let b = Button::new(("span", n))
                            .small()
                            .compact()
                            .label(if n == BARS {
                                "Все".into()
                            } else {
                                format!("{n} Д")
                            });
                        (if active { b.primary() } else { b.ghost() }).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.ws.tab_mut().view_mut(Pane::Fast).latest(n);
                                this.save(cx);
                            },
                        ))
                    })),
            )
            .child(
                icon(
                    "split",
                    IconName::LayoutDashboard,
                    "Сменить расположение графиков",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let tab = this.ws.tab_mut();
                    tab.columns = !tab.columns;
                    this.save(cx);
                })),
            )
    }

    fn pane(&self, chart: CandleChart, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.ws.tab();
        let pane = chart.pane();
        let view = chart.view();
        let index = view.cursor.unwrap_or(view.range().end - 1);
        let sample = &chart.publication().reviewed().series.points[index];
        let bar = &sample.bar.bar;
        let slow = pane == Pane::Slow;
        let title = format!("{}  ·  1Д", view.symbol.ticker());
        let mut top = h_flex()
            .h(px(34.))
            .flex_shrink_0()
            .gap_3()
            .px_3()
            .child(label(title, TEXT, 14.).font_weight(FontWeight::SEMIBOLD))
            .child(label(if slow { "Тренд" } else { "Цена" }, MUTED, 12.));
        if !compact {
            top = top.child(numeric(bar.date.clone(), MUTED, 12.));
            for (name, value) in [
                ("Откр", bar.open),
                ("Макс", bar.high),
                ("Мин", bar.low),
                ("Закр", bar.close),
            ] {
                top = top.child(numeric(
                    format!("{name} {}", price(value as f64)),
                    TEXT,
                    12.,
                ));
            }
        }
        top = top.child(div().flex_1());
        if slow {
            top = top.child(
                button(
                    "pin",
                    if tab.pinned() {
                        "Закреплён"
                    } else {
                        "Связан"
                    },
                )
                .tooltip(if tab.pinned() {
                    "Привязать к первому"
                } else {
                    "Зафиксировать инструмент второго графика"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ws.tab_mut().toggle_pin();
                    this.save(cx);
                })),
            );
        } else {
            top = top.child(label(format!("{} дн.", view.range().len()), MUTED, 12.));
        }
        let mut studies = h_flex().px_3().gap_3().flex_shrink_0().h(px(21.));
        if tab.ema {
            for i in chart::studies(pane) {
                let value = sample.ema[i].map(price).unwrap_or_else(|| "—".into());
                let item = if compact {
                    format!("{}: {value}", PERIODS[i])
                } else {
                    format!("EMA {}  {value}", PERIODS[i])
                };
                studies = studies.child(numeric(item, STUDIES[i], 12.));
            }
        }
        if slow && tab.volume && !compact {
            studies = studies.child(numeric(format!("V  {}", bar.volume), MUTED, 12.));
        }
        let compact_quote = compact.then(|| {
            numeric(
                format!("{}   {} ₽", bar.date, price(bar.close as f64)),
                TEXT,
                12.,
            )
            .px_3()
        });
        let spread = (!slow && tab.spread).then(|| {
            let last = chart.publication().reviewed().series.points.last().unwrap();
            let text = spread_text(&last.ema);
            let mut row = h_flex().relative().px_3().flex_shrink_0().h(px(21.));
            if let Some(probe) = &self.spread_probe {
                let probe = probe.clone();
                let rendered = text.clone();
                row = row.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), _, _| {
                            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                *probe.borrow_mut() = Some(rendered.clone());
                            }
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                );
            }
            row.child(numeric(text, MUTED, 12.))
        });
        let bounds = self.bounds[slow as usize].clone();
        let geometry = bounds.clone();
        let cache = self.charts[slow as usize].clone();
        let probe = self.paint_probe.clone();
        let plot = canvas(
            |_, _, _| (),
            move |rect, (), window, _| match chart.paint(rect, window, &mut cache.borrow_mut()) {
                Ok(Some(plot)) => {
                    geometry.set(plot);
                    if let Some(probe) = probe {
                        probe[slow as usize].set(Some((chart, std::time::Instant::now())));
                    }
                }
                Ok(None) => geometry.set(Bounds::default()),
                Err(error) => {
                    geometry.set(Bounds::default());
                    eprintln!("Desktop chart: {error}");
                }
            },
        )
        .size_full();
        let hit = move |x| chart::fraction(bounds.get(), x);
        let down = hit.clone();
        let scroll = hit.clone();
        let area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .cursor(gpui::CursorStyle::Crosshair)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let view = this.ws.tab_mut().view_mut(pane);
                    if event.click_count == 2 {
                        this.dragging = None;
                        view.latest(72);
                        this.save(cx);
                    } else {
                        let x = down(event.position.x);
                        view.cursor = Some(view.index(x));
                        this.dragging = Some((pane, x, *view));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let x = hit(event.position.x);
                let view = this.ws.tab_mut().view_mut(pane);
                if event.pressed_button == Some(MouseButton::Left) {
                    if let Some((source, start, initial)) = this.dragging
                        && pane == source
                    {
                        let before = *view;
                        view.pan_from(initial, x - start);
                        if before != *view {
                            this.save(cx);
                        }
                    }
                } else {
                    this.dragging = None;
                    let index = view.index(x);
                    if view.cursor != Some(index) {
                        view.cursor = Some(index);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(24.));
                let view = this.ws.tab_mut().view_mut(pane);
                this.dragging = None;
                if delta.y != px(0.) {
                    view.zoom(delta.y > px(0.), scroll(event.position.x));
                } else if delta.x != px(0.) {
                    view.pan_from(*view, f32::from(delta.x) / 650.);
                }
                this.save(cx);
                cx.stop_propagation();
            }))
            .child(plot);
        v_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .rounded_lg()
            .overflow_hidden()
            .child(top)
            .children(compact_quote)
            .when(tab.ema || slow && tab.volume, |v| v.child(studies))
            .children(spread)
            .child(area)
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width < px(1120.);
        let columns = self.ws.tab().columns;
        let compact = columns || window.viewport_size().width < px(990.);
        let [fast, slow] = CandleChart::pair(self.ws.tab(), &self.data);
        let mut split = div().flex().flex_1().min_h_0().min_w_0().gap_2();
        if !columns {
            split = split.flex_col();
        }
        let side = v_flex()
            .bg(rgb(PANEL))
            .w(px(SIDE))
            .flex_shrink_0()
            .border_r_1()
            .border_color(rgb(LINE))
            .when(self.settings, |v| v.child(self.settings(cx)))
            .when(!self.settings, |v| v.child(self.sidebar(cx)));
        let (status, color) = match self.writer.as_ref().map(Writer::status) {
            Some(Status::Failed) => ("Ошибка записи", DOWN),
            Some(Status::Ready) => ("Локальный профиль", MUTED),
            Some(Status::Saving) => {
                window.request_animation_frame();
                ("Сохранение…", MUTED)
            }
            None => ("Профиль недоступен · без записи", GOLD),
        };
        v_flex().size_full().bg(rgb(BG)).text_color(rgb(TEXT)).font_family("Segoe UI").text_size(px(13.))
            .child(self.header(cx))
            .child(div().flex().flex_1().min_h_0().child(side)
                .child(v_flex().flex_1().min_w_0().min_h_0().px_2().pb_2()
                    .child(self.instrument(narrow, cx))
                    .child(split
                        .child(self.pane(fast, compact, cx))
                        .child(self.pane(slow, compact, cx)))))
            .child(h_flex().h(px(30.)).flex_shrink_0().px_3().gap_3().bg(rgb(PANEL)).border_t_1().border_color(rgb(LINE))
                .child(label("ДЕМО  /  Синтетика 24×7", GOLD, 12.))
                .child(label("MOEX · TQBR   /   ₽ без поправок   /   МСК   /   Дни закрыты   /   Не LIVE", MUTED, 12.))
                .child(div().flex_1())
                .when(!narrow, |v| v.child(label("Колесо: масштаб    Тянуть: сдвиг    Двойной щелчок: сброс", MUTED, 11.)))
                .child(label(status, color, 11.)))
    }
}
