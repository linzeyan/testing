use std::path::Path;

use apitool_core::http;
use apitool_core::i18n::{t, tf};
use apitool_core::runner::RunItem;
use apitool_core::workbench::palette::{GREEN, ORANGE, RED, status_rgb};
use apitool_core::workbench::runner::RunState;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::response::steady;
use crate::theme;
use crate::window::ApiWindow;

#[derive(Clone, Copy, PartialEq)]
enum RunField {
    Data,
    Iterations,
    Delay,
}

/// The runner's text fields, and what they were last filled from.
pub(crate) struct RunnerFields {
    data: Entity<InputState>,
    iterations: Entity<InputState>,
    delay: Entity<InputState>,
    shown: Option<(String, usize, u64)>,
    _subscriptions: Vec<Subscription>,
}

impl RunnerFields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<ApiWindow>) -> Self {
        let data = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Optional CSV (with header row) or JSON array; one iteration per row",
            ))
        });
        let iterations = cx.new(|cx| InputState::new(window, cx));
        let delay = cx.new(|cx| InputState::new(window, cx));
        let watch = |field: RunField| {
            move |this: &mut ApiWindow,
                  input: &Entity<InputState>,
                  event: &InputEvent,
                  _: &mut Window,
                  cx: &mut Context<ApiWindow>| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let text = input.read(cx).value().to_string();
                let Some(view) = &mut this.wb.runner else {
                    return;
                };
                match field {
                    RunField::Data => view.data_path = text,
                    RunField::Iterations => {
                        if let Ok(n) = text.trim().parse::<usize>() {
                            view.iterations = n.clamp(1, 10_000);
                        }
                    }
                    RunField::Delay => {
                        if let Ok(ms) = text.trim().trim_end_matches("ms").trim().parse::<u64>() {
                            view.delay_ms = ms.min(60_000);
                        }
                    }
                }
                this.runner_ui.shown =
                    Some((view.data_path.clone(), view.iterations, view.delay_ms));
                cx.notify();
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&data, window, watch(RunField::Data)),
            cx.subscribe_in(&iterations, window, watch(RunField::Iterations)),
            cx.subscribe_in(&delay, window, watch(RunField::Delay)),
        ];
        Self {
            data,
            iterations,
            delay,
            shown: None,
            _subscriptions: subscriptions,
        }
    }
}

/// A run-order row being dragged by its grip, by its index.
#[derive(Clone)]
struct DraggedRow(usize, SharedString);

impl Render for DraggedRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(self.1.clone())
    }
}

impl ApiWindow {
    pub(crate) fn sync_runner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.refresh_run_order();
        let Some(view) = &self.wb.runner else {
            self.runner_ui.shown = None;
            return;
        };
        let now = (view.data_path.clone(), view.iterations, view.delay_ms);
        if self.runner_ui.shown.as_ref() == Some(&now) {
            return;
        }
        let ui = &self.runner_ui;
        for (input, text) in [
            (&ui.data, now.0.clone()),
            (&ui.iterations, now.1.to_string()),
            (&ui.delay, now.2.to_string()),
        ] {
            if input.read(cx).value().as_ref() != text.as_str() {
                input.update(cx, |i, cx| i.set_value(text, window, cx));
            }
        }
        self.runner_ui.shown = Some(now);
    }

    fn runner_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        cx.notify();
    }

    /// Moves the row at `from` to where the row at `to` is, the rows between shifting.
    pub(crate) fn move_run_row(
        &mut self,
        from: usize,
        to: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &mut self.wb.runner else {
            return;
        };
        if from == to || from >= view.order.len() || to >= view.order.len() {
            return;
        }
        let row = view.order.remove(from);
        view.order.insert(to, row);
        self.wb.keep_run_order();
        self.runner_changed(window, cx);
    }

    /// Run, Run again (`again`), Cancel, Close and the export all end here.
    fn start_run(&mut self, again: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.run(&self.repaint.clone(), again);
        self.runner_changed(window, cx);
    }

    fn browse_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(view) = &mut this.wb.runner {
                        view.data_path = path;
                    }
                    this.runner_changed(window, cx);
                });
            }
        })
        .detach();
    }

    fn export_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::home_dir().unwrap_or_else(|| self.wb.ws.root.clone());
        let picked = cx.prompt_for_new_path(&home, Some("apitool-run.xml"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(to))) = picked.await {
                let _ = this.update_in(cx, |this, window, cx| this.exported_run(&to, window, cx));
            }
        })
        .detach();
    }

    /// Writes the results as JUnit XML where the save dialog said.
    pub(crate) fn exported_run(&mut self, to: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.wb.export_run(to);
        self.runner_changed(window, cx);
    }

    fn run_option(
        id: &'static str,
        label: &str,
        hint: Option<&str>,
        on: bool,
        disabled: bool,
        set: fn(&mut apitool_core::workbench::runner::RunnerView, bool),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(id)
            .label(label.to_owned())
            .checked(on)
            .disabled(disabled)
            .when_some(hint, |c, hint| c.tooltip(hint.to_owned()))
            .on_click(cx.listener(move |this, on: &bool, window, cx| {
                if let Some(view) = &mut this.wb.runner {
                    let before = view.options.clone();
                    set(view, *on);
                    if view.options != before {
                        this.wb.keep_run_options();
                    }
                }
                this.runner_changed(window, cx);
            }))
    }

    fn run_order(&self, running: bool, cx: &mut Context<Self>) -> Div {
        let Some(view) = &self.wb.runner else {
            return div();
        };
        let ticked = view.order.iter().filter(|(_, on)| *on).count();
        let all = ticked == view.order.len();
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Checkbox::new("run-tick-all")
                    .label(tf("Requests ({}/{})", &[&ticked, &view.order.len()]))
                    .checked(all && ticked > 0)
                    .indeterminate(ticked > 0 && !all)
                    .disabled(running)
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        if let Some(view) = &mut this.wb.runner {
                            view.order.iter_mut().for_each(|(_, t)| *t = *on);
                        }
                        this.wb.keep_run_order();
                        this.runner_changed(window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("run-reset")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Undo2)
                    .tooltip(t("Reset to the tree's order, all ticked"))
                    .disabled(running)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.wb.reset_run_order();
                        this.runner_changed(window, cx);
                    })),
            );
        let rows = cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|i| Some(this.run_order_row(i, running, cx)?.into_any_element()))
                .collect()
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(head)
            .child(
                uniform_list("run-order", view.order.len(), rows)
                    .flex_1()
                    .min_h_0(),
            )
    }

    fn run_order_row(
        &self,
        i: usize,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let view = self.wb.runner.as_ref()?;
        let (path, on) = view.order.get(i)?;
        let (method, name) = view.shown.get(path)?;
        let name: SharedString = name.clone().into();
        let accent = cx.theme().primary;
        let muted = cx.theme().muted_foreground;
        Some({
            let dragged = DraggedRow(i, name.clone());
            div()
                .id(("run-row", i))
                .role(Role::ListItem)
                .flex()
                .items_center()
                .gap_1()
                .py_0p5()
                .text_sm()
                .border_t_2()
                .border_color(transparent_black())
                .drag_over::<DraggedRow>(move |s, _, _, _| s.border_color(accent))
                .on_drop(cx.listener(move |this, from: &DraggedRow, window, cx| {
                    this.move_run_row(from.0, i, window, cx)
                }))
                .child(
                    div()
                        .id(("run-grip", i))
                        .role(Role::Button)
                        .text_color(muted)
                        .cursor_grab()
                        .px_1()
                        .child(Icon::new(Lucide::GripVertical).xsmall())
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(t(
                                "Drag to change the order",
                            ))
                            .build(window, cx)
                        })
                        .when(!running, |grip| {
                            grip.on_drag(dragged, |row, _, _, cx| cx.new(|_| row.clone()))
                        })
                        .test_support(),
                )
                .child(
                    Checkbox::new(("run-tick", i))
                        .checked(*on)
                        .disabled(running)
                        .on_click(cx.listener(move |this, on: &bool, window, cx| {
                            if let Some(view) = &mut this.wb.runner
                                && let Some(row) = view.order.get_mut(i)
                            {
                                row.1 = *on;
                            }
                            this.wb.keep_run_order();
                            this.runner_changed(window, cx);
                        })),
                )
                .child(Self::method_label(method, px(40.)))
                .child(div().min_w_0().overflow_hidden().child(name))
                .test_support()
        })
    }

    fn run_item(&self, i: usize, item: &RunItem, open: bool, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let (red, green) = (theme::color(RED), theme::color(GREEN));
        let name = match item.response {
            Some(_) => div()
                .id(("run-result", i))
                .role(Role::Button)
                .cursor_pointer()
                .px_1()
                .rounded(cx.theme().radius)
                .when(open, |n| n.bg(cx.theme().secondary))
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(t("Show or hide the response"))
                        .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(run) = this.wb.runner.as_mut().and_then(|r| r.run.as_mut()) {
                        run.open = (run.open != Some(i)).then_some(i);
                    }
                    this.runner_changed(window, cx);
                }))
                .child(item.name.clone())
                .test_support()
                .into_any_element(),
            None => div().child(item.name.clone()).into_any_element(),
        };
        let status = match &item.status {
            Ok((code, ms)) => div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .font_semibold()
                        .text_color(theme::color(status_rgb(*code)))
                        .child(code.to_string()),
                )
                .child(div().text_color(muted).child(format!("{ms} ms"))),
            Err(_) => div().text_color(red).child("ERROR"),
        };
        let tests = (!item.tests.is_empty()).then(|| {
            let passed = item.tests.iter().filter(|t| t.passed).count();
            let color = if passed == item.tests.len() {
                green
            } else {
                red
            };
            div()
                .text_color(color)
                .child(tf("{}/{} tests", &[&passed, &item.tests.len()]))
        });
        let mut col = div().flex().flex_col().gap_0p5().text_sm().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_color(muted)
                        .child(format!("#{:<3}", item.iteration + 1)),
                )
                .child(Self::method_label(&item.method, px(40.)))
                .child(name)
                .child(status)
                .children(tests),
        );
        let indent = |text: String, color: Hsla| {
            div()
                .pl(px(28.))
                .font_family(mono.clone())
                .text_color(color)
                .child(text)
        };
        if let Err(e) = &item.status {
            col = col.child(indent(e.clone(), red));
        }
        for test in item.tests.iter().filter(|t| !t.passed) {
            let text = format!(
                "FAIL {}: {}",
                test.name,
                test.error.as_deref().unwrap_or("")
            );
            col = col.child(indent(text, red));
        }
        if let Some(r) = item.response.as_deref().filter(|_| open) {
            let mut text = format!("{} {} {}\n", r.version, r.status, r.reason);
            for (k, v) in &r.headers {
                text.push_str(&format!("{k}: {v}\n"));
            }
            text.push('\n');
            text.push_str(&http::pretty_json(&r.body).unwrap_or_else(|| r.body.clone()));
            col = col.child(
                div()
                    .id(("run-response", i))
                    .ml(px(28.))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .font_family(mono.clone())
                    .text_xs()
                    .child(text)
                    .test_support(),
            );
        }
        col
    }

    /// The collection runner, in front of the request tabs while `wb.runner_shown`.
    pub(crate) fn runner_page(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.wb.runner.as_ref()?;
        let running = view.run.as_ref().is_some_and(RunState::running);
        let muted = cx.theme().muted_foreground;
        let label = |text: &str| {
            div()
                .w(px(90.))
                .flex_none()
                .text_sm()
                .child(text.to_owned())
        };
        let has_data = !view.data_path.trim().is_empty();
        let o = &view.options;
        let settings = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label(t("Data file")))
                    .child(div().w(px(420.)).child(Input::new(&self.runner_ui.data).small().disabled(running)))
                    .child(
                        Button::new("run-data-browse")
                            .ghost()
                            .small()
                            .icon(IconName::FolderOpen)
                            .tooltip(t("CSV or JSON"))
                            .disabled(running)
                            .on_click(cx.listener(|this, _, window, cx| this.browse_data(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(label(t("Iterations")))
                    .child(
                        div()
                            .w(px(80.))
                            .id("run-iterations")
                            .when(has_data, |d| {
                                d.tooltip(|window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(t(
                                        "Set by the number of data rows",
                                    ))
                                    .build(window, cx)
                                })
                            })
                            .child(
                                Input::new(&self.runner_ui.iterations)
                                    .small()
                                    .disabled(running || has_data),
                            ),
                    )
                    .child(label(t("Delay")))
                    .child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.runner_ui.delay).small().disabled(running)),
                    )
                    .child(div().text_sm().child("ms")),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(Self::run_option("run-bail", t("Stop at the first failure"), None, view.bail, running, |v, on| v.bail = on, cx))
                    .child(Self::run_option(
                        "run-keep-vars",
                        t("Keep variable values"),
                        Some(t("Off, what the run sets still carries from request to request, but the environment and globals stay as they were")),
                        o.keep_vars,
                        running,
                        |v, on| v.options.keep_vars = on,
                        cx,
                    ))
                    .child(Self::run_option(
                        "run-empty-jar",
                        t("Run without stored cookies"),
                        Some(t("Start from an empty cookie jar")),
                        o.empty_jar,
                        running,
                        |v, on| v.options.empty_jar = on,
                        cx,
                    ))
                    .child(Self::run_option(
                        "run-save-cookies",
                        t("Save cookies after the run"),
                        Some(t("Off, the cookie jar is left as it was before the run")),
                        o.save_cookies,
                        running,
                        |v, on| v.options.save_cookies = on,
                        cx,
                    ))
                    .child(Self::run_option(
                        "run-save-responses",
                        t("Save responses"),
                        Some(t("Keep each response, with up to 32 KiB of its body, to open from the results")),
                        o.save_responses,
                        running,
                        |v, on| v.options.save_responses = on,
                        cx,
                    )),
            );
        let done = view
            .run
            .as_ref()
            .is_some_and(|r| !r.running() && !r.items.is_empty());
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .when(running, |row| {
                row.child(
                    Button::new("run-cancel")
                        .label(t("Cancel"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.wb.cancel_run();
                            this.runner_changed(window, cx);
                        })),
                )
            })
            .when(!running, |row| {
                row.child(
                    Button::new("run-start")
                        .primary()
                        .icon(IconName::Play)
                        .label(t("Run"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.start_run(false, window, cx)),
                        ),
                )
                .when(view.run.is_some(), |row| {
                    row.child(
                        Button::new("run-again")
                            .icon(IconName::RefreshCw)
                            .label(t("Run again"))
                            .tooltip(t(
                                "What these results ran: the same requests in the same order, \
                                 with the same settings",
                            ))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_run(true, window, cx)),
                            ),
                    )
                })
            })
            .child(div().flex_1())
            .child(
                Checkbox::new("run-failures-only")
                    .label(t("Failures only"))
                    .checked(view.only_failures)
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        if let Some(view) = &mut this.wb.runner {
                            view.only_failures = *on;
                        }
                        this.runner_changed(window, cx);
                    })),
            )
            .child(
                Button::new("run-export")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::Download))
                    .tooltip(t("Export the results as JUnit XML…"))
                    .disabled(!done)
                    .on_click(cx.listener(|this, _, window, cx| this.export_results(window, cx))),
            );
        let results = match &view.run {
            Some(run) => {
                let (done, failed, (passed, total)) = (run.done, run.failed, run.tests);
                let elapsed = run.finished.unwrap_or_else(|| run.started.elapsed());
                let (red, green) = (theme::color(RED), theme::color(GREEN));
                let share = done as f32 / run.total.max(1) as f32;
                let bar = div()
                    .h(px(6.))
                    .w_full()
                    .rounded_full()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .h_full()
                            .w(relative(share))
                            .rounded_full()
                            .bg(cx.theme().primary),
                    );
                let ended_early = run.finished.is_some() && done < run.total;
                let summary = div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_sm()
                    .child(
                        steady(&[&format!("{0}/{0}", run.total)])
                            .child(format!("{done}/{}", run.total)),
                    )
                    .child(steady(&["000.0 s"]).child(format!("{:.1} s", elapsed.as_secs_f32())))
                    .child(
                        steady(&[&tf("{} failed requests", &[&run.total])])
                            .text_color(if failed == 0 { green } else { red })
                            .child(match failed {
                                1 => t("1 failed request").to_owned(),
                                n => tf("{} failed requests", &[&n]),
                            }),
                    )
                    .child(
                        div()
                            .text_color(if passed == total { green } else { red })
                            .child(tf("Tests {}/{}", &[&passed, &total])),
                    )
                    .when(ended_early, |row| {
                        let why = match run.setup.bail && failed > 0 {
                            true => t("stopped at the first failure"),
                            false => t("cancelled"),
                        };
                        row.child(div().text_color(theme::color(ORANGE)).child(why))
                    });
                let items = (run.items.iter().enumerate())
                    .filter(|(_, item)| !view.only_failures || item.failed())
                    .map(|(i, item)| self.run_item(i, item, run.open == Some(i), cx))
                    .collect::<Vec<_>>();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .size_full()
                    .child(bar)
                    .child(summary)
                    .when(done > run.items.len(), |col| {
                        col.child(div().text_sm().text_color(muted).child(tf(
                            "Showing {} of {}: failures and the latest passes.",
                            &[&run.items.len(), &done],
                        )))
                    })
                    .child(
                        div()
                            .id("run-results")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(items),
                    )
            }
            None => div().text_sm().text_color(muted).child(t(
                "The ticked requests run in the order on the left, with the selected environment.",
            )),
        };
        let page = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_semibold()
                            .child(tf("Run: {}", &[&view.title])),
                    )
                    .child(
                        Button::new("run-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip(t("Close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.wb.close_runner();
                                this.runner_changed(window, cx);
                            })),
                    ),
            )
            .child(settings)
            .when(!view.error.is_empty(), |col| {
                col.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(view.error.clone()),
                )
            })
            .child(actions)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .pt_3()
                    .child(
                        div()
                            .w(px(280.))
                            .flex_none()
                            .h_full()
                            .child(self.run_order(running, cx)),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(results)),
            );
        Some(page.into_any_element())
    }
}
