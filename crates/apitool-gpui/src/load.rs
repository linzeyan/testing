use std::time::Duration;

use apitool_core::i18n::t;
use apitool_core::workbench::palette::{RED, status_rgb};
use apitool_core::workbench::tasks::LoadView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, IconName, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::named;
use crate::theme;
use crate::window::ApiWindow;

/// The load test's fields: virtual users and seconds.
pub(crate) struct LoadFields {
    pub vus: Entity<InputState>,
    pub secs: Entity<InputState>,
    /// A redraw a quarter second while a test runs, for its numbers.
    ticking: bool,
    _subscriptions: Vec<Subscription>,
}

impl LoadFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let vus = cx.new(|cx| InputState::new(window, cx));
        let secs = cx.new(|cx| InputState::new(window, cx));
        let set = |most: u64, put: fn(&mut LoadView, u64)| {
            move |this: &mut ApiWindow,
                  input: &Entity<InputState>,
                  event: &InputEvent,
                  _: &mut Window,
                  cx: &mut Context<ApiWindow>| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                if let Ok(n) = input.read(cx).value().trim().parse::<u64>()
                    && let Some(view) = &mut this.wb.load
                {
                    put(view, n.clamp(1, most));
                    cx.notify();
                }
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&vus, window, set(500, |v, n| v.vus = n as usize)),
            cx.subscribe_in(&secs, window, set(3600, |v, n| v.secs = n)),
        ];
        Self {
            vus,
            secs,
            ticking: false,
            _subscriptions: subscriptions,
        }
    }
}

fn running(view: &LoadView) -> bool {
    (view.stats.as_ref()).is_some_and(|s| s.lock().unwrap().finished.is_none())
}

impl ApiWindow {
    pub(crate) fn sync_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.wb.load else {
            return;
        };
        if running(view) {
            self.tick_load(cx);
        }
        let Some(view) = &self.wb.load else {
            return;
        };
        let ui = &self.load_ui;
        for (input, n) in [(&ui.vus, view.vus as u64), (&ui.secs, view.secs)] {
            let shown = input.read(cx).value().trim().parse::<u64>().ok();
            if shown != Some(n) {
                input.update(cx, |i, cx| i.set_value(n.to_string(), window, cx));
            }
        }
    }

    /// The title row's switch between the response and the load test.
    pub(crate) fn load_toggle(&self, cx: &mut Context<Self>) -> Button {
        Button::new("load-toggle")
            .ghost()
            .small()
            .icon(IconName::ChartPie)
            .selected(self.wb.load.is_some())
            .toggled(self.wb.load.is_some())
            .tooltip(t("Load test: many virtual users sending this request"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.wb.load = match this.wb.load.take() {
                    Some(_) => None,
                    None => Some(LoadView {
                        vus: 10,
                        secs: 30,
                        stats: None,
                        abort: None,
                    }),
                };
                this.sync(window, cx);
                cx.notify();
            }))
    }

    fn tick_load(&mut self, cx: &mut Context<Self>) {
        if self.load_ui.ticking {
            return;
        }
        self.load_ui.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let on = this.update(cx, |this, cx| {
                    cx.notify();
                    let on = this.wb.load.as_ref().is_some_and(running);
                    this.load_ui.ticking = on;
                    on
                });
                if !matches!(on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The load test in the response's place: how many, how long, and what came back.
    pub(crate) fn load_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &self.wb.load else {
            return div().into_any_element();
        };
        let on = running(view);
        let muted = cx.theme().muted_foreground;
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t("Load test")),
            )
            .child(t("Virtual users"))
            .child(
                div()
                    .w(px(64.))
                    .child(Input::new(&self.load_ui.vus).small().disabled(on)),
            )
            .child(t("Duration (s)"))
            .child(
                div()
                    .w(px(64.))
                    .child(Input::new(&self.load_ui.secs).small().disabled(on)),
            )
            .child(match on {
                true => Button::new("load-stop")
                    .small()
                    .icon(IconName::Square)
                    .label(t("Stop"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(view) = &mut this.wb.load
                            && let Some(a) = view.abort.take()
                        {
                            a.abort();
                            if let Some(s) = &view.stats {
                                let mut s = s.lock().unwrap();
                                s.finished = Some(s.started.elapsed());
                            }
                        }
                        cx.notify();
                    })),
                false => Button::new("load-start")
                    .small()
                    .icon(IconName::Play)
                    .label(t("Start"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.start_load(&this.repaint.clone());
                        this.sync(window, cx);
                        cx.notify();
                    })),
            })
            .child(div().flex_1())
            // Its own ×: the switch that opened it was the only way back to the response.
            .child(
                Button::new("load-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t("Close the load test"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.load = None;
                        this.sync(window, cx);
                        cx.notify();
                    })),
            );
        let mut pane = div()
            .id("load-pane")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .overflow_y_scroll()
            .child(bar)
            .child(div().text_sm().text_color(muted).child(t(
                "Sends the current draft (variables resolved once). Scripts are skipped.",
            )))
            .child(div().h(px(1.)).bg(cx.theme().border));
        let Some(stats) = view.stats.clone() else {
            return pane.into_any_element();
        };
        let secs = view.secs;
        let s = stats.lock().unwrap();
        let elapsed = s.elapsed().as_secs_f64();
        // Kept once done: gone, the numbers under it jumped up as they were read.
        let done = match on {
            true => (elapsed / secs as f64).clamp(0., 1.) as f32,
            false => 1.,
        };
        pane = pane.child(
            div()
                .id("load-progress")
                .flex_none()
                .h(px(6.))
                .w_full()
                .rounded_full()
                .bg(cx.theme().muted)
                .child(
                    div()
                        .h_full()
                        .w(relative(done))
                        .rounded_full()
                        .bg(cx.theme().primary),
                ),
        );
        let errors = s.error_count();
        let mut rows = vec![
            (t("Requests").to_owned(), s.count.to_string()),
            (
                t("Throughput").to_owned(),
                format!("{:.1} req/s", s.count as f64 / elapsed.max(0.001)),
            ),
        ];
        let pct = match s.count {
            0 => 0.0,
            n => errors as f64 * 100.0 / n as f64,
        };
        rows.push((t("Errors").to_owned(), format!("{errors} ({pct:.1}%)")));
        if s.count > 0 {
            rows.push((
                t("Mean").to_owned(),
                format!("{:.1} ms", s.sum_us as f64 / s.count as f64 / 1000.0),
            ));
            for p in [50.0, 90.0, 95.0, 99.0] {
                rows.push((format!("p{p}"), format!("{:.1} ms", s.percentile_ms(p))));
            }
            rows.push((
                t("Max").to_owned(),
                format!("{:.1} ms", s.max_us as f64 / 1000.0),
            ));
        }
        let mono = cx.theme().mono_font_family.clone();
        pane = pane.child(div().flex().flex_col().text_sm().children(
            rows.into_iter().enumerate().map(|(i, (k, v))| {
                div()
                    .flex()
                    .gap_4()
                    .child(div().w(px(120.)).child(k))
                    .child(named(("load-stat", i), v).font_family(mono.clone()))
            }),
        ));
        if !s.statuses.is_empty() {
            pane = pane
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_sm()
                        .child(t("Status codes")),
                )
                .children(s.statuses.iter().map(|(code, n)| {
                    div()
                        .flex()
                        .gap_4()
                        .text_sm()
                        .child(
                            div()
                                .w(px(120.))
                                .text_color(theme::color(status_rgb(*code)))
                                .child(code.to_string()),
                        )
                        .child(div().font_family(mono.clone()).child(n.to_string()))
                }));
        }
        if !s.errors.is_empty() {
            pane = pane
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_sm()
                        .child(t("Errors")),
                )
                .children(s.errors.iter().enumerate().map(|(i, (msg, n))| {
                    let first = msg.lines().next().unwrap_or_default().to_owned();
                    div()
                        .flex()
                        .gap_4()
                        .text_sm()
                        .child(
                            div()
                                .w(px(120.))
                                .font_family(mono.clone())
                                .child(n.to_string()),
                        )
                        .child(
                            named(("load-error", i), first)
                                .text_color(theme::color(RED))
                                .when(msg.contains('\n'), |d| {
                                    d.tooltip(crate::response::tip(msg.clone()))
                                }),
                        )
                }));
        }
        drop(s);
        pane.into_any_element()
    }
}
