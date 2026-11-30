//! Files dropped on a mirror or app window are sent to the phone.
//!
//! The video window belongs to GStreamer's own X connection, and X drag-and-drop messages go to the
//! client that created the target window. So the window is marked as forwarding drops to an
//! invisible window of ours (`XdndProxy`, XDND version 5); file managers then talk XDND to it. A
//! drop of files (`text/uri-list`) asks smartconnectd to send them (`send_files`), the same as the
//! phone's own Send files. Other drag types (plain text) are declined.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

const XDND_VERSION: u32 = 5;

/// Starts accepting file drops on `win` in a background thread.
pub fn start(win: u32, sid: i64, control_socket: PathBuf) {
    let spawned = std::thread::Builder::new().name(format!("dnd-{sid}")).spawn(move || {
        if let Err(e) = run(win, &control_socket) {
            eprintln!("[{sid}] drag and drop unavailable: {e}");
        }
    });
    if let Err(e) = spawned {
        eprintln!("[{sid}] drag and drop: {e}");
    }
}

struct Atoms {
    aware: u32,
    proxy: u32,
    enter: u32,
    position: u32,
    status: u32,
    leave: u32,
    drop: u32,
    finished: u32,
    selection: u32,
    type_list: u32,
    action_copy: u32,
    uri_list: u32,
    prop: u32,
}

fn run(win: u32, control_socket: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| -> Result<u32, Box<dyn std::error::Error>> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
    let a = Atoms {
        aware: atom("XdndAware")?,
        proxy: atom("XdndProxy")?,
        enter: atom("XdndEnter")?,
        position: atom("XdndPosition")?,
        status: atom("XdndStatus")?,
        leave: atom("XdndLeave")?,
        drop: atom("XdndDrop")?,
        finished: atom("XdndFinished")?,
        selection: atom("XdndSelection")?,
        type_list: atom("XdndTypeList")?,
        action_copy: atom("XdndActionCopy")?,
        uri_list: atom("text/uri-list")?,
        prop: atom("SMARTCONNECT_DROP")?,
    };
    // The proxy: never mapped, it only receives the XDND client messages and the dropped data.
    let proxy = conn.generate_id()?;
    conn.create_window(0, proxy, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())?;
    conn.change_property32(PropMode::REPLACE, proxy, a.proxy, AtomEnum::WINDOW, &[proxy])?;
    conn.change_property32(PropMode::REPLACE, proxy, a.aware, AtomEnum::ATOM, &[XDND_VERSION])?;
    conn.change_property32(PropMode::REPLACE, win, a.proxy, AtomEnum::WINDOW, &[proxy])?;
    conn.change_property32(PropMode::REPLACE, win, a.aware, AtomEnum::ATOM, &[XDND_VERSION])?;
    conn.flush()?;

    // The drag in progress: its source window and whether it offers files.
    let mut source: u32 = 0;
    let mut has_files = false;
    let send = |to: u32, type_: u32, data: [u32; 5]| -> Result<(), Box<dyn std::error::Error>> {
        conn.send_event(false, to, EventMask::NO_EVENT, ClientMessageEvent::new(32, to, type_, data))?;
        conn.flush()?;
        Ok(())
    };
    loop {
        match conn.wait_for_event()? {
            Event::ClientMessage(e) if e.type_ == a.enter => {
                let d = e.data.as_data32();
                source = d[0];
                has_files = if d[1] & 1 != 0 {
                    // More than three types: they are in the source's XdndTypeList.
                    conn.get_property(false, source, a.type_list, AtomEnum::ATOM, 0, 1024)?
                        .reply()
                        .ok()
                        .and_then(|r| r.value32().map(|v| v.collect::<Vec<u32>>()))
                        .is_some_and(|types| types.contains(&a.uri_list))
                } else {
                    d[2..5].contains(&a.uri_list)
                };
            }
            Event::ClientMessage(e) if e.type_ == a.position => {
                let d = e.data.as_data32();
                // Accept (bit 0) files with a copy; keep sending positions (bit 1).
                let flags = if has_files { 0b11 } else { 0b10 };
                let action = if has_files { a.action_copy } else { 0 };
                send(d[0], a.status, [win, flags, 0, 0, action])?;
            }
            Event::ClientMessage(e) if e.type_ == a.leave => {
                source = 0;
                has_files = false;
            }
            Event::ClientMessage(e) if e.type_ == a.drop => {
                let d = e.data.as_data32();
                source = d[0];
                if has_files {
                    conn.convert_selection(proxy, a.selection, a.uri_list, a.prop, d[2])?;
                    conn.flush()?;
                } else {
                    send(source, a.finished, [win, 0, 0, 0, 0])?;
                }
            }
            Event::SelectionNotify(e) if e.requestor == proxy && e.selection == a.selection => {
                let mut accepted = false;
                if e.property != x11rb::NONE {
                    let reply = conn.get_property(true, proxy, a.prop, AtomEnum::ANY, 0, 1 << 20)?.reply()?;
                    let paths = parse_uri_list(&String::from_utf8_lossy(&reply.value));
                    let files: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
                    if !files.is_empty() {
                        accepted = true;
                        let names: Vec<String> = files.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
                        match send_files(control_socket, &files) {
                            Ok(msg) => println!("drop: sending {} to the phone ({msg})", names.join(", ")),
                            Err(e) => eprintln!("drop: sending {} failed: {e}", names.join(", ")),
                        }
                    }
                }
                if source != 0 {
                    let action = if accepted { a.action_copy } else { 0 };
                    send(source, a.finished, [win, u32::from(accepted), action, 0, 0])?;
                }
                source = 0;
                has_files = false;
            }
            _ => {}
        }
    }
}

/// Asks smartconnectd to send `files` to the phone; returns its message.
fn send_files(socket: &std::path::Path, files: &[PathBuf]) -> Result<String, String> {
    let mut s = std::os::unix::net::UnixStream::connect(socket).map_err(|e| format!("smartconnectd: {e}"))?;
    let line = serde_json::json!({ "cmd": "send_files", "paths": files }).to_string();
    s.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(reply.trim()).map_err(|_| "no reply from smartconnectd".to_owned())?;
    let msg = v.get("message").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    if v.get("ok").and_then(serde_json::Value::as_bool) == Some(true) { Ok(msg) } else { Err(msg) }
}

/// The local paths in a `text/uri-list` (`file://`, percent-encoded).
fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    text.lines()
        .map(|l| l.trim_end_matches('\r').trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        .filter_map(|rest| rest.strip_prefix("localhost").or(Some(rest)).filter(|r| r.starts_with('/')))
        .map(|path| {
            let b = path.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
                    (b'%', Some(h), Some(l)) => {
                        out.push(h * 16 + l);
                        i += 3;
                    }
                    (c, _, _) => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            PathBuf::from(std::ffi::OsString::from_vec(out))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_uri_list;
    use std::path::PathBuf;

    #[test]
    fn uri_list() {
        assert_eq!(parse_uri_list("file:///a/b%20c.txt\r\n# x\r\nfile://localhost/d\r\nhttp://e/f\r\n"), vec![PathBuf::from("/a/b c.txt"), PathBuf::from("/d")]);
    }
}
