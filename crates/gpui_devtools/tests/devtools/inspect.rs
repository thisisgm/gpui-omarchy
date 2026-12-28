//! Drives the gallery through a real Unix socket and through standard input and output.
#![allow(
    clippy::disallowed_methods,
    reason = "a test thread has nothing else to do while it waits for a process"
)]

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead as _, BufReader, ErrorKind, Read as _, Write},
    os::unix::{
        fs::{FileTypeExt as _, PermissionsExt as _, symlink},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use gpui_devtools::inspect::{MAX_REQUEST, METHODS};
use serde_json::{Value, json};

/// How long anything may take on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

fn gallery(backend: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_devtools_gallery"));
    command
        .env("GPUI_HEADLESS_BACKEND", backend)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

/// The gallery with its inspector on a socket. Dropping it kills the process.
struct Gallery {
    process: Child,
    socket: PathBuf,
}

impl Drop for Gallery {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Gallery {
    fn start(backend: &str, socket: &Path) -> Result<Self> {
        let process = gallery(backend)
            .arg("--gpui-inspect-socket")
            .arg(socket)
            .spawn()?;
        Ok(Self {
            process,
            socket: socket.into(),
        })
    }

    fn connect(&mut self) -> Result<Client> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match UnixStream::connect(&self.socket) {
                Ok(stream) => return Client::new(stream),
                Err(error) => ensure!(Instant::now() < deadline, "connecting: {error}"),
            }
            if let Some(status) = self.process.try_wait()? {
                bail!("the gallery ended with {status}");
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait(&mut self) -> Result<ExitStatus> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.process.try_wait()? {
                return Ok(status);
            }
            ensure!(Instant::now() < deadline, "the gallery doesn't end");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    called: BTreeSet<String>,
}

impl Client {
    fn new(stream: UnixStream) -> Result<Self> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        Ok(Self {
            writer: stream.try_clone()?,
            reader: BufReader::new(stream),
            called: BTreeSet::new(),
        })
    }

    fn send(&mut self, line: &str) -> Result<()> {
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Value> {
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        serde_json::from_str(&line).with_context(|| format!("the answer is {line:?}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.called.insert(method.into());
        self.send(
            &json!({ "jsonrpc": "2.0", "id": method, "method": method, "params": params })
                .to_string(),
        )?;
        let response = self.receive()?;
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], method);
        Ok(response)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let mut response = self.request(method, params)?;
        ensure!(response.get("error").is_none(), "{method}: {response}");
        Ok(response["result"].take())
    }

    /// The code and the data of the error that a request gets.
    fn error(&mut self, method: &str, params: Value) -> Result<(i64, Value)> {
        let mut response = self.request(method, params)?;
        ensure!(response.get("result").is_none(), "{method}: {response}");
        let error = response["error"].take();
        ensure!(
            error["message"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
        let code = error["code"].as_i64().context("the error has no code")?;
        Ok((code, error["data"].clone()))
    }

    /// The only node that matches, and the revision it was found in.
    fn find(&mut self, selector: Value) -> Result<(Value, Value)> {
        let found = self.call("find", json!({ "selector": selector }))?;
        let nodes = found["nodes"].as_array().context("no list of nodes")?;
        ensure!(nodes.len() == 1, "{selector} matches {found}");
        Ok((nodes[0].clone(), found["revision"].clone()))
    }
}

fn center(node: &Value) -> Result<(f64, f64)> {
    let side = |name: &str| node["bounds"][name].as_f64().context("no bounds");
    Ok((
        side("x")? + side("width")? / 2.,
        side("y")? + side("height")? / 2.,
    ))
}

#[test]
fn every_method_works_over_a_socket() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let socket = directory.path().join("inspect.sock");
    let mut gallery = Gallery::start("software", &socket)?;
    let mut client = gallery.connect()?;

    let file = fs::symlink_metadata(&socket)?;
    assert!(file.file_type().is_socket());
    assert_eq!(file.permissions().mode() & 0o777, 0o600);

    let hello = client.call("hello", json!({}))?;
    assert_eq!(hello["methods"], json!(METHODS));
    assert_eq!(hello["draws_pixels"], true);

    let windows = client.call("windows", json!({}))?;
    let window = &windows["windows"][0];
    assert_eq!(window["title"], "Gallery");
    assert_eq!(
        (&window["width"], &window["height"], &window["scale"]),
        (&json!(480.), &json!(320.), &json!(1.))
    );
    let id = window["window"].clone();

    let tree = client.call("tree", json!({ "window": id }))?;
    let first = tree["revision"].clone();
    assert_eq!(first, window["revision"]);
    assert!(
        tree["tree"]["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.len() >= 5)
    );

    // An action on the tree it was meant for.
    let (wrap, revision) = client.find(json!({ "role": "CheckBox" }))?;
    assert_eq!(revision, first);
    assert_eq!(wrap["toggled"], "false");
    let click = |node: &Value, revision: &Value| json!({ "node": node["id"], "revision": revision, "action": "Click" });
    let done = client.call("action", click(&wrap, &first))?;
    assert_ne!(done["revision"], first);
    assert_eq!(
        client.call("debug_state", json!({}))?["state"]["wraps"],
        true
    );

    let diff = client.call("tree.diff", json!({ "since": first }))?;
    assert_eq!(diff["revision"], done["revision"]);
    let (save, _) = client.find(json!({ "role": "Button", "name": "Save" }))?;
    assert_eq!(
        diff["diff"],
        json!({
            "added": [],
            "removed": [],
            "changed": [
                {
                    "id": wrap["id"],
                    "fields": {
                        "focused": { "from": null, "to": true },
                        "toggled": { "from": "false", "to": "true" },
                    },
                },
                { "id": save["id"], "fields": { "focused": { "from": true, "to": null } } },
            ],
        })
    );

    // The same action again comes from a tree that is gone, so it does nothing.
    let (code, data) = client.error("action", click(&wrap, &first))?;
    assert_eq!((code, &data["revision"]), (-32001, &done["revision"]));
    assert_eq!(
        client.call("debug_state", json!({}))?["state"]["wraps"],
        true
    );

    // Saving takes half a second on the app's clock, and no time on ours.
    let (save, revision) = client.find(json!({ "role": "Button", "name": "Save" }))?;
    client.call("action", click(&save, &revision))?;
    let started = client.call("clock", json!({}))?["elapsed_ms"].clone();
    client.call("clock", json!({ "advance_ms": 100 }))?;
    assert_eq!(client.call("debug_state", json!({}))?["state"]["saved"], 0);
    let waited = client.call(
        "wait",
        json!({ "for": { "role": "Status", "name": "Saved" }, "timeout_ms": 2000 }),
    )?;
    assert!(
        waited["waited_ms"]
            .as_u64()
            .is_some_and(|waited| (380..=450).contains(&waited)),
        "{waited}"
    );
    assert_eq!(client.call("debug_state", json!({}))?["state"]["saved"], 1);
    assert_eq!(started, 0);

    let (x, y) = center(&wrap)?;
    client.call(
        "input",
        json!({ "events": [{ "click": { "x": x, "y": y } }, { "key": "tab" }] }),
    )?;
    assert_eq!(
        client.call("debug_state", json!({}))?["state"]["wraps"],
        false
    );

    client.call(
        "window.resize",
        json!({ "width": 600, "height": 400, "scale": 2 }),
    )?;
    let path = directory.path().join("window.png");
    let snap = client.call("snap", json!({ "path": path }))?;
    assert_eq!(
        (&snap["width"], &snap["height"]),
        (&json!(1200), &json!(800))
    );
    let light = fs::read(&path)?;
    assert_eq!(
        image::load_from_memory(&light)?.to_rgba8().dimensions(),
        (1200, 800)
    );

    client.call(
        "window.appearance",
        json!({ "appearance": "dark", "mirrored": true }),
    )?;
    let window = client.call("windows", json!({}))?["windows"][0].clone();
    assert_eq!(
        (&window["appearance"], &window["mirrored"]),
        (&json!("dark"), &json!(true))
    );
    let snap = client.call("snap", json!({}))?;
    let dark = BASE64_STANDARD.decode(snap["png_base64"].as_str().context("no image")?)?;
    let dark = image::load_from_memory(&dark)?.to_rgba8();
    assert_eq!(dark.get_pixel(0, 0).0, [0x16, 0x18, 0x1d, 0xff]);

    let audit = client.call("a11y.audit", json!({ "scope": "frame_and_hover" }))?;
    assert_eq!(audit["report"]["passed"], true, "{audit}");
    assert_eq!(
        audit["report"]["checked"].as_array().map(Vec::len),
        Some(15)
    );

    assert_eq!(client.call("quit", json!({}))?, json!({}));
    assert!(gallery.wait()?.success());
    assert!(!socket.exists(), "the socket is left behind");

    let methods: BTreeSet<String> = METHODS.iter().map(|method| method.to_string()).collect();
    assert_eq!(client.called, methods, "a method was never called");
    println!("called {} methods over a Unix socket", methods.len());
    Ok(())
}

#[test]
fn mistakes_get_the_errors_of_the_protocol() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut gallery = Gallery::start("noop", &directory.path().join("inspect.sock"))?;
    let mut client = gallery.connect()?;

    let raw: [(&str, i64, Value); 12] = [
        ("{", -32700, Value::Null),
        ("\u{0}", -32700, Value::Null),
        ("7", -32600, Value::Null),
        ("[]", -32600, Value::Null),
        (r#"{"id":1,"method":"hello"}"#, -32600, json!(1)),
        (
            r#"{"jsonrpc":"1.0","id":1,"method":"hello"}"#,
            -32600,
            json!(1),
        ),
        (
            r#"{"jsonrpc":"2.0","id":{},"method":"hello"}"#,
            -32600,
            Value::Null,
        ),
        (r#"{"jsonrpc":"2.0","id":1,"method":2}"#, -32600, json!(1)),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":3}"#,
            -32600,
            json!(1),
        ),
        (
            r#"{"jsonrpc":"2.0","id":"a","method":"nothing"}"#,
            -32601,
            json!("a"),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":[1]}"#,
            -32602,
            json!(1),
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"hello","params":{"x":1}}"#,
            -32602,
            json!(1),
        ),
    ];
    for (line, code, id) in raw {
        client.send(line)?;
        let response = client.receive()?;
        assert_eq!(
            (&response["error"]["code"], &response["id"]),
            (&json!(code), &id),
            "{line}: {response}"
        );
    }

    let (heading, revision) = client.find(json!({ "role": "Heading" }))?;
    let calls = [
        ("snap", json!({}), -32003),
        ("tree", json!({ "window": "12345" }), -32005),
        ("tree.diff", json!({ "since": 99 }), -32002),
        ("wait", json!({ "for": {} }), -32602),
        (
            "wait",
            json!({ "for": { "name": "Never" }, "timeout_ms": 50 }),
            -32004,
        ),
        ("clock", json!({ "advance_ms": 60_001 }), -32602),
        ("clock", json!({ "advance_ms": -1 }), -32602),
        ("input", json!({ "events": [{ "key": "a-b" }] }), -32602),
        ("window.resize", json!({ "width": 0, "height": 10 }), -32602),
        (
            "window.resize",
            json!({ "width": 1e9, "height": 10 }),
            -32602,
        ),
        ("window.appearance", json!({}), -32602),
        (
            "action",
            json!({ "node": "1", "revision": revision, "action": "Click" }),
            -32005,
        ),
        (
            "action",
            json!({ "node": heading["id"], "revision": revision, "action": "Click" }),
            -32006,
        ),
        (
            "action",
            json!({ "node": heading["id"], "action": "Click" }),
            -32602,
        ),
    ];
    for (method, params, code) in calls {
        let (found, _) = client.error(method, params.clone())?;
        assert_eq!(found, code, "{method} {params}");
    }

    // Nothing answers a notification, even one that fails.
    client.send(r#"{"jsonrpc":"2.0","method":"nothing"}"#)?;
    client.send(r#"[{"jsonrpc":"2.0","method":"hello"}]"#)?;
    client.send(
        r#"[{"jsonrpc":"2.0","id":1,"method":"clock"},{"jsonrpc":"2.0","method":"clock"},4]"#,
    )?;
    let batch = client.receive()?;
    assert_eq!(batch.as_array().map(Vec::len), Some(2), "{batch}");
    assert_eq!(batch[0]["id"], 1);
    assert_eq!(batch[1]["error"]["code"], -32600);
    let long = format!("[{}]", vec!["{}"; 65].join(","));
    client.send(&long)?;
    assert_eq!(client.receive()?["error"]["code"], -32600);

    client.call("quit", json!({}))?;
    assert!(gallery.wait()?.success());
    Ok(())
}

#[test]
fn a_client_cannot_exhaust_the_app_or_disturb_others() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut gallery = Gallery::start("noop", &directory.path().join("inspect.sock"))?;
    let mut steady = gallery.connect()?;
    steady.call("hello", json!({}))?;

    // A line without an end is refused as soon as it is too long, and its connection ends.
    let mut endless = gallery.connect()?;
    let chunk = vec![b'a'; 64 * 1024];
    let mut sent = 0;
    while sent < 4 * MAX_REQUEST {
        match endless.writer.write(&chunk) {
            Ok(count) => sent += count,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                ) =>
            {
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    assert!(sent < 4 * MAX_REQUEST, "the app read {sent} bytes");

    // Clients that ask for much and read nothing only wait themselves.
    let mut greedy = gallery.connect()?;
    greedy.writer.set_nonblocking(true)?;
    let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tree\"}\n".repeat(1000);
    let mut asked = 0;
    for _ in 0..200 {
        match greedy.writer.write(request.as_bytes()) {
            Ok(count) => asked += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                steady.call("hello", json!({}))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    assert!(asked < 200 * request.len(), "the app never stopped reading");
    steady.call("hello", json!({}))?;
    drop(greedy);

    // More clients than the app serves at once wait for their turn.
    let mut crowd = Vec::new();
    for _ in 0..12 {
        crowd.push(gallery.connect()?);
    }
    steady.call("hello", json!({}))?;
    drop(crowd);
    let mut late = gallery.connect()?;
    late.call("hello", json!({}))?;

    // Half a request, then the end of the connection.
    let mut broken = gallery.connect()?;
    broken.writer.write_all(b"{\"jsonrpc\"")?;
    drop(broken);
    steady.call("quit", json!({}))?;
    assert!(gallery.wait()?.success());
    Ok(())
}

#[test]
fn an_endless_stream_of_notifications_keeps_nobody_waiting() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut gallery = Gallery::start("noop", &directory.path().join("inspect.sock"))?;
    let mut endless = gallery.connect()?;
    let mut other = gallery.connect()?;
    // Long enough for a busy machine, and shorter than the stream.
    other
        .writer
        .set_read_timeout(Some(Duration::from_secs(20)))?;

    let is_done = AtomicBool::new(false);
    let (started, has_started) = mpsc::channel();
    let answered = thread::scope(|scope| {
        let is_done = &is_done;
        scope.spawn(move || {
            let notifications = "{\"jsonrpc\":\"2.0\",\"method\":\"hello\"}\n".repeat(5000);
            while !is_done.load(Ordering::Relaxed)
                && endless.writer.write_all(notifications.as_bytes()).is_ok()
            {
                let _ = started.send(());
            }
        });
        // More was sent than the socket holds, so the app is reading and always finds more.
        let answered = has_started
            .recv()
            .context("the stream never started")
            .and_then(|()| (0..20).try_for_each(|_| other.call("hello", json!({})).map(drop)));
        is_done.store(true, Ordering::Relaxed);
        answered
    });
    answered?;
    other.call("quit", json!({}))?;
    assert!(gallery.wait()?.success());
    Ok(())
}

/// What the gallery prints when it can't open `socket`.
fn refusal(socket: &Path) -> Result<String> {
    let output = gallery("noop")
        .arg("--gpui-inspect-socket")
        .arg(socket)
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    Ok(String::from_utf8(output.stderr)?)
}

#[test]
fn the_socket_replaces_nothing_but_its_own_leftovers() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = |name: &str| directory.path().join(name);

    let file = path("file");
    fs::write(&file, "keep")?;
    assert!(refusal(&file)?.contains("isn't a socket"));
    let link = path("link");
    symlink(path("target"), &link)?;
    assert!(refusal(&link)?.contains("isn't a socket"));
    assert!(!path("target").exists());
    let folder = path("folder");
    fs::create_dir(&folder)?;
    let linked_folder = path("linked");
    symlink(&folder, &linked_folder)?;
    assert!(refusal(&linked_folder.join("inspect.sock"))?.contains("symbolic link"));
    assert!(fs::read_dir(&folder)?.next().is_none());
    assert!(refusal(&path("missing").join("inspect.sock"))?.contains("inspect.sock"));
    assert_eq!(fs::read_to_string(&file)?, "keep");

    // A socket that something listens on is left alone, and one that nothing does is replaced.
    let socket = path("inspect.sock");
    let listener = UnixListener::bind(&socket)?;
    assert!(refusal(&socket)?.contains("another process listens"));
    drop(listener);
    assert!(socket.exists());
    let mut gallery = Gallery::start("noop", &socket)?;
    let mut client = gallery.connect()?;
    client.call("hello", json!({}))?;

    // What took the socket's place meanwhile isn't removed.
    fs::remove_file(&socket)?;
    fs::write(&socket, "new")?;
    client.call("quit", json!({}))?;
    assert!(gallery.wait()?.success());
    assert_eq!(fs::read_to_string(&socket)?, "new");
    Ok(())
}

#[test]
fn a_long_path_and_a_failing_app_leave_no_socket() -> Result<()> {
    let directory = tempfile::tempdir()?;
    // Longer than the 108 bytes that the address of a socket has room for.
    let folder = directory.path().join("a".repeat(120));
    fs::create_dir(&folder)?;
    let socket = folder.join("inspect.sock");
    let output = gallery("noop")
        .arg("--gpui-inspect-socket")
        .arg(&socket)
        .args(["--gpui-script", "/nonexistent"])
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("/nonexistent"));
    assert!(fs::read_dir(&folder)?.next().is_none());
    Ok(())
}

#[test]
fn every_method_works_over_standard_input_and_output() -> Result<()> {
    let mut process = gallery("software")
        .args(["--gpui-inspect-socket", "-", "--gpui-scale", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = process.stdin.take().context("no input")?;
    let mut output = BufReader::new(process.stdout.take().context("no output")?);
    let mut call = |method: &str, params: Value| -> Result<Value> {
        writeln!(
            input,
            "{}",
            json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
        )?;
        let mut line = String::new();
        output.read_line(&mut line)?;
        let response: Value = serde_json::from_str(&line)?;
        ensure!(response.get("error").is_none(), "{method}: {response}");
        Ok(response["result"].clone())
    };
    let found = call(
        "find",
        json!({ "selector": { "name": "Save", "role": "Button" } }),
    )?;
    let revision = found["revision"].clone();
    let node = found["nodes"][0]["id"].clone();
    let requests = [
        ("hello", json!({})),
        ("windows", json!({})),
        ("tree", json!({})),
        ("a11y.audit", json!({})),
        (
            "action",
            json!({ "node": node, "revision": revision, "action": "Click" }),
        ),
        ("tree.diff", json!({ "since": revision })),
        ("wait", json!({ "for": { "name": "Saved" } })),
        ("clock", json!({ "advance_ms": 10 })),
        (
            "input",
            json!({ "events": [{ "mouse_move": { "x": 5, "y": 5 } }] }),
        ),
        ("window.resize", json!({ "width": 300, "height": 200 })),
        ("window.appearance", json!({ "appearance": "dark" })),
        ("debug_state", json!({})),
    ];
    let mut called: BTreeSet<&str> = ["find", "snap", "quit"].into();
    for (method, params) in requests {
        call(method, params)?;
        called.insert(method);
    }
    let snap = call("snap", json!({}))?;
    assert_eq!(
        (&snap["width"], &snap["height"]),
        (&json!(600), &json!(400))
    );
    call("quit", json!({}))?;
    assert_eq!(called, METHODS.into());
    assert!(process.wait()?.success());
    Ok(())
}

#[test]
fn the_end_of_input_ends_the_app() -> Result<()> {
    let mut process = gallery("noop")
        .args(["--gpui-inspect-socket", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = process.stdin.take().context("no input")?;
    // The last line has no line break.
    input.write_all(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"clock\"}")?;
    drop(input);
    let mut answers = String::new();
    process
        .stdout
        .take()
        .context("no output")?
        .read_to_string(&mut answers)?;
    assert_eq!(answers.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&answers)?,
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "elapsed_ms": 0 } })
    );
    assert!(process.wait()?.success());
    Ok(())
}
