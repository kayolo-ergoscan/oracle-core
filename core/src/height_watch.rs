//! Height comes from the node log the moment it writes `New height`.
//! `/info` is only the backup, and it gives up after 200 ms.
//! The tip is published before the headers are read, so a prepared refresh can be posted
//! without waiting for that second request.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Condvar;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use reqwest::blocking::Client;

static TIP: AtomicU64 = AtomicU64::new(0);
/// Last `fullHeight` from `/info`. The log tip moves first, while the node is still applying the block.
static FULL: AtomicU64 = AtomicU64::new(0);
static HEADERS: Mutex<Option<(u64, String)>> = Mutex::new(None);
static WAKE_LOCK: Mutex<()> = Mutex::new(());
static WAKE: Condvar = Condvar::new();

const READ_TIMEOUT: Duration = Duration::from_millis(200);

pub(crate) fn current_tip() -> Option<u64> {
    let h = TIP.load(Ordering::Relaxed);
    if h == 0 {
        None
    } else {
        Some(h)
    }
}

/// Applied height from `/info`. Lags `current_tip` while a block is still being applied.
pub(crate) fn full_height() -> Option<u64> {
    let h = FULL.load(Ordering::Relaxed);
    if h == 0 {
        None
    } else {
        Some(h)
    }
}

/// Body of `GET /blocks/lastHeaders/10` taken for this tip, if that read succeeded.
pub(crate) fn headers_body(tip: u64) -> Option<String> {
    let slot = HEADERS.lock().unwrap();
    let (height, body) = slot.as_ref()?;
    if *height == tip {
        Some(body.clone())
    } else {
        None
    }
}

/// Sleep at most `pause`, but wake immediately when the tip changes.
pub(crate) fn wait_for(pause: Duration) {
    let Ok(guard) = WAKE_LOCK.lock() else {
        thread::sleep(pause);
        return;
    };
    let _ = WAKE.wait_timeout(guard, pause);
}

fn poke() {
    WAKE.notify_all();
}

fn client() -> Client {
    Client::builder()
        .connect_timeout(READ_TIMEOUT)
        .timeout(READ_TIMEOUT)
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub(crate) fn spawn(node_url: String) {
    thread::spawn(|| watch_node_log());
    thread::spawn(move || {
        let http = client();
        let root = node_url.trim_end_matches('/').to_string();
        let info = format!("{root}/info");
        let headers_url = format!("{root}/blocks/lastHeaders/10");
        loop {
            if let Some(h) = read_height(&http, &info) {
                FULL.store(h, Ordering::Relaxed);
                publish_tip(h);
                if headers_body(h).is_none() && current_tip() == Some(h) {
                    if let Some(body) = read_headers(&http, &headers_url) {
                        if current_tip() == Some(h) {
                            *HEADERS.lock().unwrap() = Some((h, body));
                            log::info!("Height headers ready: tip={h}");
                            poke();
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
}

/// The node writes `New height N` before `/info` answers. That line is the earlier clock.
fn watch_node_log() {
    // The node's log file, e.g. `~/.ergo/ergo.log`. Unset: this earlier clock is off and the
    // header poll alone moves the height.
    let path = match std::env::var("ORACLE_NODE_LOG") {
        Ok(p) if !p.trim().is_empty() => p,
        _ => {
            log::info!("Height log watch off: set ORACLE_NODE_LOG to the node's ergo.log");
            return;
        }
    };
    let path = path.as_str();
    let mut file = match std::fs::File::open(path) {
        Ok(mut f) => {
            let _ = std::io::Seek::seek(&mut f, std::io::SeekFrom::End(0));
            f
        }
        Err(err) => {
            log::warn!("Height log is not open: {err}");
            return;
        }
    };
    let mut pos = std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0)).unwrap_or(0);
    let mut carry = String::new();
    loop {
        let len = file.metadata().map(|m| m.len()).unwrap_or(pos);
        if len < pos {
            if let Ok(mut again) = std::fs::File::open(path) {
                let _ = std::io::Seek::seek(&mut again, std::io::SeekFrom::End(0));
                pos = std::io::Seek::seek(&mut again, std::io::SeekFrom::End(0)).unwrap_or(0);
                file = again;
                carry.clear();
            }
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        if len > pos {
            let _ = std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(pos));
            let mut buf = vec![0u8; (len - pos).min(256 * 1024) as usize];
            match std::io::Read::read(&mut file, &mut buf) {
                Ok(0) => {}
                Ok(n) => {
                    pos += n as u64;
                    carry.push_str(&String::from_utf8_lossy(&buf[..n]));
                    while let Some(i) = carry.find('\n') {
                        let line = carry[..i].to_string();
                        carry.drain(..=i);
                        if let Some(h) = height_from_log_line(&line) {
                            publish_tip(h);
                        }
                    }
                    if carry.len() > 8192 {
                        carry.clear();
                    }
                }
                Err(_) => {}
            }
        }
        if log_rotated(&file, path) {
            if let Ok(mut again) = std::fs::File::open(path) {
                pos = std::io::Seek::seek(&mut again, std::io::SeekFrom::End(0)).unwrap_or(0);
                file = again;
                carry.clear();
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn log_rotated(file: &std::fs::File, path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let open_ino = file.metadata().map(|m| m.ino());
    let path_ino = std::fs::metadata(path).map(|m| m.ino());
    match (open_ino, path_ino) {
        (Ok(a), Ok(b)) => a != b,
        _ => true,
    }
}

fn height_from_log_line(line: &str) -> Option<u64> {
    let rest = line.split("New height ").nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Returns true when this call moved the tip forward.
fn publish_tip(h: u64) -> bool {
    let prev = TIP.fetch_max(h, Ordering::Relaxed);
    if h <= prev {
        return false;
    }
    if prev != 0 {
        log::info!("Height is {h}");
    }
    poke();
    true
}

fn read_height(http: &Client, url: &str) -> Option<u64> {
    let text = http.get(url).send().ok()?.text().ok()?;
    let body = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    body.get("fullHeight").and_then(|v| v.as_u64())
}

fn read_headers(http: &Client, url: &str) -> Option<String> {
    let text = http.get(url).send().ok()?.text().ok()?;
    if text.trim_start().starts_with('[') {
        Some(text)
    } else {
        None
    }
}
