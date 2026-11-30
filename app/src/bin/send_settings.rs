//! Dev tool: sends settings to the running overlay and starts preview mode.
//! Usage: send_settings <preset name | path to settings json | off> [hold_seconds]
//! Preview ends 3 s after the last message, so `hold_seconds` keeps it alive with heartbeats.
use lyrics_core::{Settings, ipc};

fn main() {
    let mut args = std::env::args().skip(1);
    let arg = args.next().unwrap_or_else(|| "modern".into());
    let hold: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    if arg == "off" {
        println!("sent: {}", ipc::send(ipc::CMD_PREVIEW_OFF, &[]));
        return;
    }
    let s = if let Ok(text) = std::fs::read_to_string(&arg) {
        serde_json::from_str::<Settings>(&text).expect("bad settings json")
    } else {
        Settings::default().with_preset(&arg).expect("unknown preset")
    };
    println!("sent: {}", ipc::send(ipc::CMD_SETTINGS, serde_json::to_string(&s).unwrap().as_bytes()));
    for _ in 0..hold {
        std::thread::sleep(std::time::Duration::from_secs(1));
        ipc::send(ipc::CMD_HEARTBEAT, &[0]);
    }
    if hold > 0 {
        ipc::send(ipc::CMD_PREVIEW_OFF, &[]);
    }
}
