use std::path::PathBuf;
use std::time::Duration;

use apitool_core::model::{Auth, Body, KeyValue, NatsSubject, Request, Topic};
use apitool_core::stream::Event;
use apitool_core::workbench::tabs::ReqTab;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, EntityId, SharedString, TestAppContext, WindowHandle};

use super::{click, click_id, draft, open, settle, show, workspace};
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

/// A window on a request saved as `edit` makes it, with the variables the tests fill in.
fn stream_window(
    name: &str,
    edit: impl FnOnce(&mut Request),
    cx: &mut TestAppContext,
) -> (Handle, Entity<ApiWindow>, PathBuf) {
    cx.executor().allow_parking();
    let (ws, path) = workspace(name, "");
    let mut req = ws.load_request(&path).unwrap();
    edit(&mut req);
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    view.update(cx, |v, _| {
        v.wb.vars.insert("device".into(), "tester".into());
        v.wb.vars.insert("host".into(), "127.0.0.1:1".into());
    });
    show(&view, path.clone(), handle, cx);
    (handle, view, path)
}

fn wait(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    done: impl Fn(&ApiWindow) -> bool,
) {
    for _ in 0..500 {
        // Messages ask for a frame a little later, on the window's clock.
        cx.executor().advance_clock(Duration::from_millis(250));
        settle(handle, cx);
        if view.read_with(cx, |v, _| done(v)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let events = view.read_with(cx, |v, _| v.wb.stream.as_ref().map(|s| s.events()));
    panic!("timed out; events: {events:?}");
}

fn events(v: &ApiWindow) -> Vec<Event> {
    (v.wb.stream.as_ref())
        .map(|s| s.events().into_iter().map(|(_, e)| e).collect())
        .unwrap_or_default()
}

fn got(v: &ApiWindow, text: &str) -> bool {
    events(v)
        .iter()
        .any(|e| matches!(e, Event::In(t) if t == text))
}

fn said(v: &ApiWindow, start: &str) -> bool {
    (events(v).iter()).any(|e| matches!(e, Event::Info(s) if s.starts_with(start)))
}

/// Replaces a field's text as typing over a selection does.
fn retype(input: EntityId, text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
        if !text.is_empty() {
            window.input(text, cx);
        }
    })
    .unwrap();
    settle(handle, cx);
}

/// Picks the item at `ix` of the open dropdown menu.
fn pick_item(ix: usize, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn compose(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> EntityId {
    view.read_with(cx, |v, _| v.streams.compose.entity_id())
}

fn error(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    view.read_with(cx, |v, _| v.wb.compose.error.clone())
}

fn tab(view: &Entity<ApiWindow>, tab: ReqTab, handle: Handle, cx: &mut TestAppContext) {
    view.update(cx, |v, cx| v.pick_req_tab(tab, cx));
    settle(handle, cx);
}

fn shown(handle: Handle, cx: &mut TestAppContext, id: impl Into<gpui_kit::ElementId>) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

fn label(
    handle: Handle,
    cx: &mut TestAppContext,
    id: impl Into<gpui_kit::ElementId>,
) -> Option<String> {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| {
        window.find(id).label().map(str::to_owned)
    })
    .unwrap()
}

/// The numbers the log's rows are drawn for, oldest first.
fn rows(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) -> Vec<(u64, Event)> {
    let all = view.read_with(cx, |v, _| {
        let events = events(v);
        (0..events.len() as u64).zip(events).collect::<Vec<_>>()
    });
    all.into_iter()
        .filter(|(n, _)| shown(handle, cx, ("stream-row", *n as usize)))
        .collect()
}

fn ins(v: &ApiWindow) -> usize {
    (events(v).iter())
        .filter(|e| matches!(e, Event::In(_)))
        .count()
}

/// On a live WebSocket: the box is there before Connect with Send greyed, a message saved
/// in the request comes back from its list, hex goes out as bytes (a typo stays in the box
/// with the reason), a row opens whole and closes, and the log narrows to received
/// messages and to text.
#[gpui_kit::test]
fn stream_messages_are_saved_and_the_log_filtered(cx: &mut TestAppContext) {
    let addr = apitool_core::stream::tests::ws_echo();
    let (handle, view, _) = stream_window(
        "ws",
        |r| (r.method, r.url) = ("WS".into(), format!("ws://{addr}/")),
        cx,
    );
    assert!(shown(handle, cx, "stream-note"), "what Connect does");
    assert_eq!(label(handle, cx, "send").as_deref(), Some("Connect"));
    let input = compose(&view, cx);
    retype(input, "early", handle, cx);
    click("compose-send", handle, cx);
    assert!(
        events_of(&view, cx).is_empty(),
        "nothing goes out before Connect"
    );

    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.stream.as_ref().is_some_and(|s| s.outgoing.is_some())
    });
    assert!(shown(handle, cx, "disconnect"));
    let say = |text: &str, n: usize, cx: &mut TestAppContext| {
        retype(input, text, handle, cx);
        click("compose-send", handle, cx);
        wait(&view, handle, cx, |v| ins(v) == n);
    };
    say("hello alpha", 1, cx);
    click("save-message", handle, cx);
    assert_eq!(draft(&view, cx).messages, ["hello alpha"]);
    say("beta", 2, cx);
    retype(input, "gamma", handle, cx);
    super::press("secondary-enter", handle, cx);
    wait(&view, handle, cx, |v| ins(v) == 3);
    assert_eq!(
        events_of(&view, cx)
            .iter()
            .filter(|e| **e == Event::Out("gamma".into()))
            .count(),
        1,
        "Cmd+Enter sends the box once on a live connection"
    );
    let drawn = rows(&view, handle, cx);
    assert_eq!(drawn.len(), 7, "open, three out, three in: {drawn:?}");

    click("ws-encoding", handle, cx);
    pick_item(2, handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.compose.encoding), 2);
    say("de ad", 4, cx);
    let bytes = "<binary, 2 bytes> de ad";
    assert!(
        view.read_with(cx, |v, _| got(v, bytes)),
        "sent and echoed as bytes"
    );
    retype(input, "de a", handle, cx);
    click("compose-send", handle, cx);
    assert!(error(&view, cx).contains("Not hex"), "{}", error(&view, cx));
    assert!(shown(handle, cx, "compose-error"));

    let beta = (drawn.iter())
        .find(|(_, e)| *e == Event::Out("beta".into()))
        .unwrap()
        .0;
    click_id(("stream-row", beta as usize), handle, cx);
    let selected = view.read_with(cx, |v, _| v.wb.stream.as_ref().unwrap().selected.clone());
    assert_eq!(selected, Some((beta, "beta".into())));
    assert!(shown(handle, cx, "stream-detail"));
    click("stream-detail-close", handle, cx);
    let selected = view.read_with(cx, |v, _| v.wb.stream.as_ref().unwrap().selected.clone());
    assert!(selected.is_none());

    click("received-only", handle, cx);
    let drawn = rows(&view, handle, cx);
    assert!(
        drawn.iter().all(|(_, e)| matches!(e, Event::In(_))) && drawn.len() == 4,
        "{drawn:?}"
    );
    let filter = view.read_with(cx, |v, _| v.streams.filter.input.entity_id());
    retype(filter, "ALPHA", handle, cx);
    let drawn = rows(&view, handle, cx);
    assert_eq!(
        drawn.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>(),
        [Event::In("hello alpha".into())]
    );

    retype(input, "", handle, cx);
    click("saved-messages", handle, cx);
    click_id(("saved", 0usize), handle, cx);
    let (kept, boxed) = view.read_with(cx, |v, cx| {
        (
            v.wb.compose.text.clone(),
            v.streams.compose.read(cx).value().to_string(),
        )
    });
    assert_eq!(
        (kept.as_str(), boxed.as_str()),
        ("hello alpha", "hello alpha")
    );
}

fn events_of(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<Event> {
    view.read_with(cx, |v, _| events(v))
}

fn mqtt(r: &mut Request, port: u16) {
    (r.method, r.url) = ("MQTT".into(), format!("mqtt://127.0.0.1:{port}"));
    r.auth = Auth::Basic {
        username: "u".into(),
        password: "p".into(),
    };
    let m = &mut r.mqtt;
    (m.will_topic, m.will_payload) = ("status/{{device}}".into(), "offline".into());
    (m.will_qos, m.will_retain) = (1, true);
    m.client_id = "tester".into();
    let topic = |filter: &str| Topic {
        filter: filter.into(),
        ..Default::default()
    };
    m.topics = vec![topic("a/#"), topic("denied")];
}

/// Topics subscribe on Connect, Send publishes where the request says (a topic that can't
/// be published to is refused beside the box), unticking a topic while connected
/// unsubscribes it, and Disconnect says goodbye.
#[gpui_kit::test]
fn mqtt_subscribes_publishes_and_disconnects(cx: &mut TestAppContext) {
    let port = apitool_core::mqtt::tests::broker();
    let (handle, view, _) = stream_window("mqtt", |r| mqtt(r, port), cx);
    tab(&view, ReqTab::Topics, handle, cx);
    let filters = view.read_with(cx, |v, cx| {
        (v.streams.topics.iter())
            .map(|f| f.input.read(cx).value().to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(filters, ["a/#", "denied"]);
    click("send", handle, cx);
    wait(&view, handle, cx, |v| got(v, "[a/1] hello"));

    let input = compose(&view, cx);
    retype(input, "ping", handle, cx);
    let topic = view.read_with(cx, |v, _| v.streams.mqtt_topic.input.entity_id());
    for (to, why) in [("", "needs a topic"), ("cmd/#", "subscribing")] {
        retype(topic, to, handle, cx);
        click("compose-send", handle, cx);
        assert!(error(&view, cx).contains(why), "{}", error(&view, cx));
    }
    view.update(cx, |v, _| {
        let d = &mut v.wb.open.as_mut().unwrap().draft;
        d.mqtt.user_properties = vec![KeyValue::new("unit", "C")];
    });
    retype(topic, "cmd", handle, cx);
    assert_eq!(draft(&view, cx).mqtt.topic, "cmd");
    click("compose-send", handle, cx);
    assert!(error(&view, cx).contains("MQTT 5"), "{}", error(&view, cx));
    view.update(cx, |v, _| {
        v.wb.open
            .as_mut()
            .unwrap()
            .draft
            .mqtt
            .user_properties
            .clear();
    });
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| got(v, "[a/echo] echo cmd ping"));

    click_id((SharedString::from("topic-on"), 1usize), handle, cx);
    assert!(!draft(&view, cx).mqtt.topics[1].enabled);
    wait(&view, handle, cx, |v| {
        events(v).contains(&Event::Info("unsubscribed: denied".into()))
    });

    click("disconnect", handle, cx);
    wait(&view, handle, cx, |v| {
        matches!(events(v).last(), Some(Event::Closed(_)))
    });
    assert_eq!(
        events_of(&view, cx).last(),
        Some(&Event::Closed("disconnected".into()))
    );
    assert_eq!(label(handle, cx, "send").as_deref(), Some("Connect"));
}

/// MQTT 5's properties can't be set on 3.1.1, and the tab offers the switch; once on 5,
/// what's typed there, user properties too (an unticked one not), goes out with each
/// publish, variables filled in, and the broker echoes it back.
#[gpui_kit::test]
fn mqtt_5_publishes_user_properties(cx: &mut TestAppContext) {
    let port = apitool_core::mqtt::tests::broker_v5();
    let (handle, view, _) = stream_window(
        "mqtt5",
        |r| {
            mqtt(r, port);
            r.mqtt.topic = "cmd".into();
            (r.mqtt.will_content_type, r.mqtt.will_expiry_secs) = ("text/plain".into(), 300);
        },
        cx,
    );
    tab(&view, ReqTab::Properties, handle, cx);
    let content_type = view.read_with(cx, |v, _| v.streams.content_type.input.entity_id());
    retype(content_type, "text/plain", handle, cx);
    assert_eq!(draft(&view, cx).mqtt.content_type, "", "greyed on 3.1.1");
    click("use-mqtt5", handle, cx);
    assert!(draft(&view, cx).settings.mqtt_v5);

    retype(content_type, "text/plain", handle, cx);
    let response = view.read_with(cx, |v, _| v.streams.response_topic.input.entity_id());
    retype(response, "reply/{{device}}", handle, cx);
    let expiry = view.read_with(cx, |v, _| v.streams.expiry.entity_id());
    retype(expiry, "60", handle, cx);
    let table = view.read_with(cx, |v, _| v.streams.properties.clone());
    let field = |row, col, cx: &mut TestAppContext| table.read_with(cx, |t, _| t.field(row, col));
    let key = field(None, 0, cx);
    super::type_into(key, "from", handle, cx);
    let value = field(Some(0), 1, cx);
    super::type_into(value, "{{device}}", handle, cx);
    let key = field(None, 0, cx);
    super::type_into(key, "off", handle, cx);
    click_id(
        (SharedString::from("mqtt-properties-on"), 1usize),
        handle,
        cx,
    );
    let m = draft(&view, cx).mqtt;
    assert_eq!(
        (
            m.content_type.as_str(),
            m.response_topic.as_str(),
            m.expiry_secs
        ),
        ("text/plain", "reply/{{device}}", 60)
    );
    let props: Vec<_> = (m.user_properties.iter())
        .map(|p| (p.key.as_str(), p.value.as_str(), p.enabled))
        .collect();
    assert_eq!(props, [("from", "{{device}}", true), ("off", "", false)]);

    click("send", handle, cx);
    wait(&view, handle, cx, |v| got(v, "[a/1] hello"));
    retype(compose(&view, cx), "ping", handle, cx);
    click("compose-send", handle, cx);
    let tags = "content-type=text/plain · response-topic=reply/tester · expiry=60s";
    let echo = format!("[a/echo · {tags} · from=tester] echo cmd ping");
    wait(&view, handle, cx, |v| got(v, &echo));
    click("disconnect", handle, cx);
    wait(&view, handle, cx, |v| !v.wb.stream.as_ref().unwrap().live);
}

fn nats(r: &mut Request, port: u16, subjects: Vec<NatsSubject>) {
    (r.method, r.url) = ("NATS".into(), format!("nats://127.0.0.1:{port}"));
    r.nats.subjects = subjects;
}

fn subject(subject: &str) -> NatsSubject {
    NatsSubject {
        subject: subject.into(),
        ..Default::default()
    }
}

/// NATS in the window: subjects subscribed on Connect, a publish refused beside the box
/// until it names one subject, headers and variables sent with it, a request answered,
/// and a subject unticked while connected unsubscribed then and there.
#[gpui_kit::test]
fn nats_subscribes_publishes_asks_and_disconnects(cx: &mut TestAppContext) {
    let port = apitool_core::nats::tests::server();
    let (handle, view, _) = stream_window(
        "nats",
        |r| {
            nats(r, port, vec![subject("orders.>"), subject("audit")]);
            r.headers = vec![KeyValue::new("Trace", "{{host}}")];
        },
        cx,
    );
    tab(&view, ReqTab::Subjects, handle, cx);
    assert!(
        shown(handle, cx, ("subject-queue", 0usize)),
        "a plain subscription"
    );
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        events(v).contains(&Event::Info("subscribed: audit".into()))
    });

    retype(compose(&view, cx), "ping", handle, cx);
    let to = view.read_with(cx, |v, _| v.streams.nats_subject.input.entity_id());
    for (s, why) in [("", "needs a subject"), ("orders.*", "subscribing")] {
        retype(to, s, handle, cx);
        click("compose-send", handle, cx);
        assert!(error(&view, cx).contains(why), "{}", error(&view, cx));
    }
    retype(to, "orders.new", handle, cx);
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| {
        got(v, "[orders.new · Trace=127.0.0.1:1] ping")
    });

    retype(to, "svc.echo", handle, cx);
    click("nats-send", handle, cx);
    pick_item(1, handle, cx);
    assert_eq!(
        draft(&view, cx).nats.send,
        apitool_core::model::NatsSend::Request
    );
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| {
        got(v, "[reply to svc.echo · Trace=127.0.0.1:1] ping")
    });

    click_id((SharedString::from("subject-on"), 1usize), handle, cx);
    wait(&view, handle, cx, |v| {
        events(v).contains(&Event::Info("unsubscribed: audit".into()))
    });
    click("disconnect", handle, cx);
    wait(&view, handle, cx, |v| {
        matches!(events(v).last(), Some(Event::Closed(_)))
    });
    assert_eq!(
        events_of(&view, cx).last(),
        Some(&Event::Closed("disconnected".into()))
    );
}

/// Connect asks too before a NATS server gets the login in a file nobody picked.
#[gpui_kit::test]
fn regression_fb20261231g_connect_asks_before_a_login_leaves(cx: &mut TestAppContext) {
    let logins = apitool_core::nats::tests::Logins::default();
    let port = apitool_core::nats::tests::server_noting(logins.clone());
    let (handle, view, _) = stream_window("creds-ask", |r| nats(r, port, vec![]), cx);
    let file = view.read_with(cx, |v, _| v.wb.ws.root.join("team.creds"));
    std::fs::write(&file, apitool_core::nats::tests::CREDS).unwrap();
    let real = apitool_core::uploads::shown(&file.canonicalize().unwrap());
    let edit = |file: String, cx: &mut TestAppContext| {
        view.update(cx, |v, _| {
            v.wb.open.as_mut().unwrap().draft.settings.nats_creds = file
        });
    };
    edit(file.display().to_string(), cx);
    let connect = |cx: &mut TestAppContext| {
        view.update(cx, |v, _| v.wb.stream = None);
        settle(handle, cx);
        click("send", handle, cx);
        wait(&view, handle, cx, |v| {
            v.wb.dialog.is_some() || !events(v).is_empty()
        });
    };
    let sent = || logins.lock().unwrap().len();
    connect(cx);
    assert_eq!(sent(), 0, "signed in without being asked");
    assert_eq!(
        label(handle, cx, ("upload-value", 1usize)),
        Some(real.clone())
    );
    let server = Some(format!("127.0.0.1:{port}"));
    assert_eq!(label(handle, cx, ("upload-value", 0usize)), server);
    click("upload-cancel", handle, cx);
    wait(
        &view,
        handle,
        cx,
        |v| matches!(events(v).last(), Some(Event::Error(e)) if e.contains(&real)),
    );
    assert_eq!(sent(), 0);

    let opened = |v: &ApiWindow| matches!(events(v).last(), Some(Event::Open(_)));
    connect(cx);
    click("upload-send", handle, cx);
    wait(&view, handle, cx, opened);
    assert_eq!(sent(), 1);
    connect(cx);
    assert!(view.read_with(cx, |v, _| opened(v)), "allowed before");

    let chosen = file.with_file_name("chosen.creds");
    std::fs::copy(&file, &chosen).unwrap();
    tab(&view, ReqTab::Settings, handle, cx);
    let form = view.read_with(cx, |v, _| v.settings.clone());
    cx.update_window(handle.into(), |_, window, cx| {
        let path = chosen.display().to_string();
        form.update(cx, |f, cx| f.creds_picked(path, window, cx))
    })
    .unwrap();
    settle(handle, cx);
    let used = draft(&view, cx).settings.nats_creds;
    assert_eq!(used, chosen.display().to_string());
    connect(cx);
    assert!(view.read_with(cx, |v, _| opened(v)), "picked");
    assert_eq!(sent(), 3);
}

/// JetStream and a key-value bucket against a real server: a row naming a stream reads
/// it, a JetStream publish says where it was stored, the streams are listed, and the
/// Key-value tab puts a value (its variable filled in) and gets it back.
#[gpui_kit::test]
fn nats_reads_a_stream_and_a_bucket(cx: &mut TestAppContext) {
    let server = apitool_core::nats::tests::real(&[("ORDERS", "orders.>")], &["config"]);
    let (handle, view, _) = stream_window(
        "nats-js",
        |r| {
            let mut row = subject("orders.>");
            row.stream = "ORDERS".into();
            nats(r, server.port, vec![row]);
            (r.nats.subject, r.nats.send) = (
                "orders.new".into(),
                apitool_core::model::NatsSend::JetStream,
            );
        },
        cx,
    );
    tab(&view, ReqTab::Subjects, handle, cx);
    assert!(
        shown(handle, cx, ("nats-from", 0usize)),
        "a stream is read from a place"
    );
    click("list-streams", handle, cx);
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        said(v, "subscribed: orders.> in ORDERS (new)")
    });
    assert!(
        !view.read_with(cx, |v, _| said(v, "stream ORDERS")),
        "nothing was asked before Connect"
    );
    retype(compose(&view, cx), "ping", handle, cx);
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| {
        got(v, "[orders.new · ORDERS #1] ping")
    });
    assert!(view.read_with(cx, |v, _| said(v, "orders.new: stored in ORDERS as #1")));
    click("list-streams", handle, cx);
    wait(&view, handle, cx, |v| said(v, "stream ORDERS: orders.>"));

    tab(&view, ReqTab::Kv, handle, cx);
    click("kv-keys", handle, cx);
    let ids = view.read_with(cx, |v, _| {
        let s = &v.streams;
        [&s.bucket, &s.key, &s.value].map(|f| f.input.entity_id())
    });
    for (id, text) in ids.into_iter().zip(["config", "mode", "{{host}}"]) {
        retype(id, text, handle, cx);
    }
    click("kv-put", handle, cx);
    wait(&view, handle, cx, |v| {
        said(v, "kv config: put mode, revision 1")
    });
    assert!(
        !view.read_with(cx, |v, _| said(v, "kv config: keys")),
        "Keys did nothing without a bucket"
    );
    click("kv-get", handle, cx);
    wait(&view, handle, cx, |v| {
        got(v, "[kv config · mode · rev 1] 127.0.0.1:1")
    });
}

/// Without a .proto the server is asked for its methods (Send waits for one to be picked);
/// a unary one sends, a streaming one connects, takes messages (a typo refused before it
/// reaches the wire) and ends with a half-close the server finishes.
#[gpui_kit::test]
fn grpc_streams_connect_take_messages_and_end(cx: &mut TestAppContext) {
    let (_, url) = apitool_core::grpc::tests::greeter();
    let (handle, view, _) = stream_window(
        "grpc",
        |r| {
            (r.method, r.url) = ("GRPC".into(), url);
            r.body = Body::Json {
                text: r#"{"name": "ada"}"#.into(),
            };
        },
        cx,
    );
    assert!(shown(handle, cx, "grpc-error"), "press ↻");
    let ready = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| window.find("send").disabled())
            .unwrap()
    };
    assert_eq!(ready(cx), Some(true), "a call needs its method");
    click("grpc-reload", handle, cx);
    wait(
        &view,
        handle,
        cx,
        |v| matches!(&v.wb.grpc_methods, Some((_, Ok(list))) if list.len() == 2),
    );
    let names = view.read_with(cx, |v, _| match &v.wb.grpc_methods {
        Some((_, Ok(list))) => list.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        _ => Vec::new(),
    });
    let pick = |name: &str, cx: &mut TestAppContext| {
        click("rpc", handle, cx);
        let ix = names.iter().position(|n| n == name).unwrap();
        pick_item(ix, handle, cx);
        assert_eq!(draft(&view, cx).rpc, name);
    };
    pick("greet.v1.Greeter/Hello", cx);
    assert_eq!(
        label(handle, cx, "send").as_deref(),
        Some("Send"),
        "a unary method sends"
    );
    pick("greet.v1.Greeter/Chat", cx);
    assert_eq!(label(handle, cx, "send").as_deref(), Some("Connect"));
    click("send", handle, cx);
    wait(&view, handle, cx, |v| ins(v) == 1);

    let input = compose(&view, cx);
    retype(input, r#"{"nmae": "bob"}"#, handle, cx);
    click("compose-send", handle, cx);
    assert!(error(&view, cx).contains("nmae"), "{}", error(&view, cx));
    retype(input, r#"{"name": "bob"}"#, handle, cx);
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| ins(v) == 2);

    click("end-stream", handle, cx);
    wait(&view, handle, cx, |v| !v.wb.stream.as_ref().unwrap().live);
    assert_eq!(
        events_of(&view, cx),
        [
            Event::Open("calling greet.v1.Greeter/Chat".into()),
            Event::Out(r#"{"name":"ada"}"#.into()),
            Event::In(r#"{"message":"hi ada x0"}"#.into()),
            Event::Out(r#"{"name": "bob"}"#.into()),
            Event::In(r#"{"message":"hi bob x0"}"#.into()),
            Event::Closed("OK".into()),
        ]
    );
}

/// A .proto on a share is read once the folder button chose it, and the next start knows:
/// `load_uploads` is what it reads.
#[gpui_kit::test]
fn regression_fb20261231h_a_proto_on_a_share_is_read_once_picked(cx: &mut TestAppContext) {
    let file = r"\\gpui-proto.test\share\a.proto";
    let theirs = |r: &mut Request| (r.method, r.proto) = ("GRPC".into(), file.into());
    let (handle, view, _) = stream_window("proto-share", theirs, cx);
    let waits = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| match &v.wb.grpc_methods {
            Some((_, Err(e))) => e.contains("only used once it's picked"),
            _ => panic!("not looked for"),
        })
    };
    assert!(waits(cx));
    click("proto-browse", handle, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file.into()]));
    settle(handle, cx);
    assert!(!waits(cx));
    assert_eq!(draft(&view, cx).proto, file);
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_uploads());
    assert!(kept.contains("gpui-proto.test"), "{kept}");
}

/// A .proto path has room to be read, and typing one lists its methods.
#[gpui_kit::test]
fn the_proto_path_has_room(cx: &mut TestAppContext) {
    let (proto, _) = apitool_core::grpc::tests::greeter();
    let (handle, view, _) = stream_window("proto", |r| r.method = "GRPC".into(), cx);
    let field = view.read_with(cx, |v, _| v.streams.proto.input.entity_id());
    let width = cx
        .update_window(handle.into(), |_, window, _| {
            window.find(("input", field)).bounds().size.width
        })
        .unwrap();
    assert!(width > gpui_kit::px(280.), "{width:?}");
    retype(field, &proto, handle, cx);
    assert_eq!(draft(&view, cx).proto, proto);
    let listed = view.read_with(cx, |v, _| match &v.wb.grpc_methods {
        Some((source, Ok(list))) => (source.clone(), list.len()),
        _ => (String::new(), 0),
    });
    assert_eq!(listed, (proto, 2));
    assert!(shown(handle, cx, "rpc"));
}
