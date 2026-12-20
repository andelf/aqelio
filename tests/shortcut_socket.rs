use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::Duration;

const MODULE: &str = concat!(env!("OUT_DIR"), "/aqelio-shortcuts.so");
const PRELUDE: &str = r#"
local open = assert(package.loadlib(os.getenv('AQELIO_TEST_MODULE'), 'luaopen_aqelio_shortcuts'))()
local path = os.getenv('AQELIO_TEST_SOCKET')
"#;

fn lua(path: &std::path::Path, code: &str) -> Command {
    let mut cmd = Command::new("timeout");
    cmd.args([
        "5s",
        env!("AQELIO_TEST_LUA"),
        "-e",
        &format!("{PRELUDE}{code}"),
    ])
    .env("AQELIO_TEST_MODULE", MODULE)
    .env("AQELIO_TEST_SOCKET", path);
    cmd
}

#[test]
fn shortcut_events_stay_ordered_and_collection_closes_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shortcuts.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let mut child = lua(
        &path,
        r#"
assert(io.read('*l') == 'start')
local socket = open(path)
assert(socket:send('down\n', true))
assert(socket:send('interrupt\n', false))
assert(socket:send('up\n', false))
socket = nil
collectgarbage('collect')
assert(io.read('*l') == 'closed')
"#,
    )
    .stdin(Stdio::piped())
    .spawn()
    .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "start").unwrap();
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("Lua did not connect: {err}"),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    for expected in ["down\n", "interrupt\n", "up\n"] {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, expected);
    }
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    writeln!(input, "closed").unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn unavailable_and_stalled_daemons_do_not_block_lua() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shortcuts.sock");
    assert!(lua(&path, "assert(not open(path):send('down', true))")
        .status()
        .unwrap()
        .success());

    let _listener = UnixListener::bind(&path).unwrap();
    assert!(lua(
        &path,
        r#"
local socket = open(path)
assert(socket:send('down', true))
local packet = string.rep('x', 1024)
for _ = 1, 1000 do
  if not socket:send(packet, false) then
    assert(not socket:send('up', false))
    return
  end
end
error('socket never reported backpressure')
"#,
    )
    .status()
    .unwrap()
    .success());
}
