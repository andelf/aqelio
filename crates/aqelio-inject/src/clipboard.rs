use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
use wl_clipboard_rs::{copy, paste};

type Selection = Vec<(String, Vec<u8>)>;
const LIMIT: usize = 16 * 1024 * 1024;
const TEXT_MIMES: &[&str] = &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

fn offered_types() -> Result<Vec<String>> {
    match paste::get_mime_types_ordered(paste::ClipboardType::Regular, paste::Seat::Unspecified) {
        Ok(types) => Ok(types),
        Err(paste::Error::ClipboardEmpty) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn snapshot() -> Result<Selection> {
    let types = offered_types()?;
    if types.len() > 32 {
        bail!("clipboard advertises too many formats to preserve");
    }
    let mut remaining = LIMIT;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saved = Vec::new();
    for mime in types {
        let (mut pipe, _) = paste::get_contents(
            paste::ClipboardType::Regular,
            paste::Seat::Unspecified,
            paste::MimeType::Specific(&mime),
        )?;
        fcntl_setfl(&pipe, fcntl_getfl(&pipe)? | OFlags::NONBLOCK)?;
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let timeout = Timespec {
                tv_sec: wait.as_secs() as _,
                tv_nsec: wait.subsec_nanos() as _,
            };
            if wait.is_zero()
                || poll(&mut [PollFd::new(&pipe, PollFlags::IN)], Some(&timeout))? == 0
            {
                bail!("timed out preserving the previous clipboard");
            }
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) if n <= remaining => {
                    remaining -= n;
                    bytes.extend_from_slice(&buffer[..n]);
                }
                Ok(_) => bail!("clipboard exceeds the 16 MiB preservation limit"),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e.into()),
            }
        }
        saved.push((mime, bytes));
    }
    Ok(saved)
}

// Local CLI commands exit after delivery, so a separate process serves the
// restored clipboard for both the CLI and the daemon until it is replaced.
const OWNER_ARG: &str = "--aqelio-clipboard-owner";

pub fn clipboard_owner_if_requested() -> Option<Result<()>> {
    (std::env::args_os().nth(1).as_deref() == Some(OWNER_ARG.as_ref())).then(|| {
        let selection: Selection = serde_json::from_reader(BufReader::new(io::stdin().lock()))?;
        let sources = selection
            .into_iter()
            .map(|(mime, bytes)| copy::MimeSource {
                mime_type: copy::MimeType::Specific(mime),
                source: copy::Source::Bytes(bytes.into_boxed_slice()),
            })
            .collect();
        let mut options = copy::Options::new();
        options.foreground(true).omit_additional_text_mime_types(true);
        let owner = options.prepare_copy_multi(sources)?;
        writeln!(io::stdout().lock(), "ready")?;
        owner.serve()?;
        Ok(())
    })
}

fn offer(selection: Selection) -> Result<()> {
    if selection.is_empty() {
        copy::clear(copy::ClipboardType::Regular, copy::Seat::All)?;
        return Ok(());
    }
    let mut child = Command::new(std::env::current_exe()?)
        .arg(OWNER_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start clipboard owner")?;
    let mut input = BufWriter::new(child.stdin.take().context("clipboard owner stdin")?);
    let mut output = BufReader::new(child.stdout.take().context("clipboard owner stdout")?);
    let result = serde_json::to_writer(&mut input, &selection)
        .map_err(anyhow::Error::from)
        .and_then(|_| input.flush().context("write clipboard selection"));
    drop(input);
    let mut ready = String::new();
    let acknowledged = output.read_line(&mut ready);
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    result?;
    acknowledged?;
    if ready.trim_end() != "ready" {
        bail!("clipboard owner could not publish the selection");
    }
    Ok(())
}

pub fn paste(
    text: &str,
    restore: bool,
    delay: Duration,
    send: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if !restore {
        super::copy_to_clipboard(text)?;
        return send();
    }
    let saved = snapshot().context("preserve clipboard before paste")?;
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let marker = format!(
        "application/x-aqelio-paste-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    let mut temporary: Selection = TEXT_MIMES
        .iter()
        .map(|mime| (mime.to_string(), text.as_bytes().to_vec()))
        .collect();
    temporary.push((marker.clone(), Vec::new()));
    offer(temporary)?;
    let sent = send();
    if sent.is_ok() {
        std::thread::sleep(delay);
    }
    if offered_types()?.contains(&marker) {
        offer(saved).context("restore previous clipboard")?;
    }
    sent
}
