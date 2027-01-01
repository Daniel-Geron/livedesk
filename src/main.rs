//! livedesk: a live view of a window for Claude, and its own mouse and keyboard in it.
//! It speaks the Model Context Protocol over standard input and output, one JSON message a line.
mod capture;
mod desk;
mod input;
mod page;
mod picture;
mod pointer;
mod start;
mod taskbar;
mod uia;
mod user;
mod win;

use desk::{Desk, Reply, STOP};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE};

/// Set when the other side has hung up.
static END: AtomicBool = AtomicBool::new(false);

const INSTRUCTIONS: &str = "\
A live view of windows on this PC, with a mouse and keyboard of your own. You work in one window while the user goes on \
working in another: their pointer doesn't move, their window keeps the focus, and yours can be behind theirs or covered. \
Where they can see your window, they see your pointer, too: an orange arrow.\n\
It acts on the real PC, so the user's own rules about when their screen and programs may be used apply here just the same.\n\
Nearly all the time goes into the calls between the steps, not into the steps. So put the whole way into one act call, as \
far as you can foresee it: names instead of positions, wait_for instead of a fixed wait, and a look or read step wherever \
you want to see something on the way. act waits until the window has gone quiet and brings back the new picture, so \
there's no need to look again afterwards.\n\
To know what a page says, read it: that's its whole text at once, instead of a picture for every bit of scrolling.\n\
If a program isn't open yet, use open: started any other way, it may land in front of the user and take what they type.\n\
If the user comes into your window, leave it to them. You share one clipboard with them, so type text instead of pasting \
it, and only copy something when there's no other way.";

fn tools() -> Value {
    let window = json!({"type": ["string", "integer"], "description": "Its number, or words from the program's name and title, like \"firefox github\""});
    let spot = json!({"anyOf": [{"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, {"type": "string"}]});
    let with = |mut v: Value, text: &str| {
        v["description"] = text.into();
        v
    };
    let from = json!({"type": "integer", "description": "Where to read on in a long text: the character to start at"});
    let links = json!({"type": "boolean", "description": "When reading, also list the links with their addresses"});
    let area = json!({"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
        "description": "Zoom in: [left, top, right, bottom] in the last picture. The new picture shows only that part, larger"});
    let steps = json!({"type": "array", "minItems": 1, "items": {"type": "object", "description": "One of click, type, set, key, scroll, drag, hover, wait_for, wait, look or read, with what belongs to it", "properties": {
        "click": with(spot.clone(), "The name of a button, link or other control, also one further down the page, or [x, y] in the last picture from before this call"),
        "button": {"enum": ["left", "right", "middle"]},
        "times": {"type": "integer", "description": "2 for a double click; also repeats a key"},
        "hold": {"type": "string", "description": "Keys to hold while clicking, like \"ctrl\""},
        "type": {"type": "string", "description": "Text to type where the focus is. \\n presses Enter, \\t presses Tab"},
        "set": with(spot.clone(), "The name or position of a field whose whole content becomes text, or of a slider that goes to that number"),
        "text": {"type": "string"},
        "key": {"type": "string", "description": "A key or shortcut: \"enter\", \"ctrl+shift+t\", \"pagedown\""},
        "scroll": {"type": "number", "description": "Wheel notches: positive is down (or right)"},
        "at": {"type": "array", "items": {"type": "number"}, "description": "Where to scroll; the middle if left out"},
        "sideways": {"type": "boolean"},
        "drag": {"type": "array", "items": {"type": "number"}, "description": "[from x, from y, to x, to y], for sliders, drawing and selecting text. Not for dragging files or links"},
        "hover": with(spot, "[x, y] or a name; puts the pointer there without clicking. What opens then stays open for the next steps"),
        "wait_for": {"type": "string", "description": "A text that has to show up anywhere in the page or in the title, or \"change\""},
        "seconds": {"type": "number", "description": "How long to wait_for it, 10 if left out"},
        "wait": {"type": "number", "description": "At most this many milliseconds, less if the window has reacted and gone quiet. Rarely needed: every step already waits for that"},
        "look": {"anyOf": [{"type": "boolean"}, {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4}], "description": "true for a picture at this point, or the part of the last picture to zoom in on: [left, top, right, bottom]"},
        "controls": {"type": "boolean", "description": "When looking, also list buttons, fields and texts with their names and positions"},
        "read": {"type": "boolean", "description": "true for the whole text of the page at this point"},
        "from": from,
        "links": links
    }}});
    json!([
        {
            "name": "windows",
            "description": "Lists the open windows, front to back: number, program, title, size and state.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "look",
            "description": "A picture of a window as it is right now, also when it's covered or minimized. Positions everywhere are pixels in the last picture you got of that window.",
            "inputSchema": {"type": "object", "required": ["window"], "properties": {
                "window": with(window.clone(), "Its number, or words from the program's name and title, like \"firefox github\". \"screen\" or \"screen 2\" shows a whole monitor, only to look at"),
                "area": area,
                "controls": {"type": "boolean", "description": "Also list buttons, fields and texts with their names and positions"}
            }},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "read",
            "description": "The whole text of the page or document in a window, also what's out of view, with its title and address. Much quicker than scrolling through it. Pictures, buttons and fields stand in it as [name] or [image].",
            "inputSchema": {"type": "object", "required": ["window"], "properties": {
                "window": window,
                "from": from,
                "links": links
            }},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "open",
            "description": "Starts a program behind the user's windows, or opens a file or folder there, and returns a picture of the new window.",
            "inputSchema": {"type": "object", "required": ["what"], "properties": {
                "what": {"type": "string", "description": "A program's name in the Start menu, like \"Steam\", a whole path, or an address. Web pages get a window of their own in the user's browser"},
                "another": {"type": "boolean", "description": "Open one more window of a program that's open already"},
                "controls": {"type": "boolean", "description": "Also list buttons, fields and texts with their names and positions"},
                "steps": {"type": "array", "items": {"type": "object"}, "description": "What to do in the new window right away: the same steps as in act"}
            }}
        },
        {
            "name": "act",
            "description": "Does a list of steps in a window with your own mouse and keyboard, waits until the window is quiet, and returns the new picture. It stops at the first step that doesn't work. An orange ring shows where your pointer was. Example: {\"window\": \"firefox\", \"steps\": [{\"click\": \"Lesson 2\"}, {\"wait_for\": \"Lesson 2 of 9\"}, {\"read\": true}, {\"click\": \"Next\"}, {\"wait_for\": \"Lesson 3 of 9\"}, {\"read\": true}]}",
            "inputSchema": {"type": "object", "required": ["window", "steps"], "properties": {
                "window": window,
                "steps": steps,
                "area": area
            }}
        },
        {
            "name": "watch",
            "description": "Several pictures over time, for things that move or take a while. It starts with what happened since your last picture, because the window is recorded between your calls; with 0 seconds you get only that.",
            "inputSchema": {"type": "object", "required": ["window"], "properties": {
                "window": window,
                "seconds": {"type": "number", "description": "How long to watch, up to 60; 3 if left out"},
                "until": {"type": "string", "description": "Stop early at \"change\", at \"quiet\" (nothing new for a second), or when this text shows up"},
                "pictures": {"type": "integer", "description": "At most this many, up to 10; 5 if left out"}
            }},
            "annotations": {"readOnlyHint": true}
        }
    ])
}

fn call(desk: &mut Desk, params: &Value) -> Reply {
    let a = &params["arguments"];
    let result = catch_unwind(AssertUnwindSafe(|| match params["name"].as_str().unwrap_or("") {
        "windows" => Ok(Reply { text: win::list(), parts: vec![], failed: false }),
        "look" => desk.look(a),
        "read" => desk.read(a),
        "open" => desk.open(a),
        "act" => desk.act(a),
        "watch" => desk.watch(a),
        other => Err(format!("There's no tool called \"{other}\".")),
    }));
    let result = result.unwrap_or_else(|_| Err("livedesk ran into a bug of its own; looking again usually helps.".into()));
    result.unwrap_or_else(|text| Reply { text, parts: vec![], failed: true })
}

fn answer(reply: Reply) -> Value {
    let mut content = vec![];
    if !reply.text.is_empty() || reply.parts.is_empty() {
        content.push(json!({"type": "text", "text": reply.text}));
    }
    for (text, jpeg) in reply.parts {
        content.push(json!({"type": "text", "text": text}));
        if let Some(jpeg) = jpeg {
            content.push(json!({"type": "image", "data": picture::base64(&jpeg), "mimeType": "image/jpeg"}));
        }
    }
    json!({"content": content, "isError": reply.failed})
}

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn respond(desk: &mut Desk, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let params = &message["params"];
    let result = match message["method"].as_str()? {
        "initialize" => {
            let wanted = params["protocolVersion"].as_str().unwrap_or("");
            json!({
                "protocolVersion": VERSIONS.iter().find(|v| **v == wanted).unwrap_or(&VERSIONS[0]),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "livedesk", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => answer(call(desk, params)),
        other => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {other}")}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn main() {
    if std::env::args().any(|a| a == "--no-pointer") {
        pointer::OFF.store(true, Ordering::Relaxed);
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE); // gives this thread an input queue
    }
    // Read on a thread of its own, so that a cancellation is noticed while a call is running or waiting.
    let (send, messages) = channel::<Value>();
    let state = Arc::new(Mutex::new((Value::Null, vec![]))); // the call that's running, and the cancelled ones
    let shared = state.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(message) = serde_json::from_str::<Value>(line.trim_start_matches('\u{feff}')) else { continue };
            if message["method"] == "notifications/cancelled" {
                let id = message["params"]["requestId"].clone();
                let mut state = shared.lock().unwrap();
                if state.0 == id {
                    STOP.store(true, Ordering::Relaxed);
                }
                state.1.push(id);
            } else if send.send(message).is_err() {
                return;
            }
        }
        END.store(true, Ordering::Relaxed);
        STOP.store(true, Ordering::Relaxed);
    });
    let mut desk = Desk::default();
    while !END.load(Ordering::Relaxed) {
        match messages.recv_timeout(desk.pause()) {
            Ok(message) => {
                let id = message["id"].clone();
                let cancelled = {
                    let mut state = state.lock().unwrap();
                    state.0 = id.clone();
                    state.1.contains(&id)
                };
                let reply = if cancelled { None } else { respond(&mut desk, &message) };
                {
                    let mut state = state.lock().unwrap();
                    state.0 = Value::Null;
                    state.1.retain(|c| *c != id);
                    STOP.store(false, Ordering::Relaxed);
                }
                if let Some(reply) = reply {
                    let mut out = std::io::stdout().lock();
                    if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => desk.tidy(false),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    desk.tidy(true);
}
