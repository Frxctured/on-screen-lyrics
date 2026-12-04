//! Dev tool: publishes a fake "now playing" session (Windows SMTC, or MPRIS on Linux) so the overlay can be tested
//! without a working player.
//! Usage: fake_player [artist] [title] [album] [duration_s] [start_pos_s]

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, d: &str| a.get(i).cloned().unwrap_or_else(|| d.to_string());
    let (artist, title, album) = (arg(0, "Queen"), arg(1, "Bohemian Rhapsody"), arg(2, "A Night at the Opera"));
    let dur: i64 = arg(3, "355").parse().expect("duration_s");
    let pos: i64 = arg(4, "0").parse().expect("start_pos_s");
    if let Err(e) = imp::run(artist, title, album, dur, pos) {
        eprintln!("fake_player: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
#[path = "mpris.rs"]
mod imp;

#[cfg(windows)]
mod imp {
    use windows::Media::{MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControlsTimelineProperties};
    use windows::Media::Playback::MediaPlayer;
    use windows::Foundation::TimeSpan;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::core::*;

    pub fn run(artist: String, title: String, album: String, dur: i64, pos: i64) -> Result<()> {
        let ts = |s: i64| TimeSpan { Duration: s * 10_000_000 };
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        let player = MediaPlayer::new()?;
        player.CommandManager()?.SetIsEnabled(false)?;
        let smtc = player.SystemMediaTransportControls()?;
        smtc.SetIsEnabled(true)?;
        smtc.SetIsPlayEnabled(true)?;
        smtc.SetIsPauseEnabled(true)?;
        let up = smtc.DisplayUpdater()?;
        up.SetType(MediaPlaybackType::Music)?;
        let m = up.MusicProperties()?;
        m.SetArtist(&HSTRING::from(artist))?;
        m.SetTitle(&HSTRING::from(title))?;
        m.SetAlbumTitle(&HSTRING::from(album))?;
        up.Update()?;
        let tl = SystemMediaTransportControlsTimelineProperties::new()?;
        tl.SetStartTime(ts(0))?;
        tl.SetMinSeekTime(ts(0))?;
        tl.SetMaxSeekTime(ts(dur))?;
        tl.SetEndTime(ts(dur))?;
        tl.SetPosition(ts(pos))?;
        smtc.UpdateTimelineProperties(&tl)?;
        smtc.SetPlaybackStatus(MediaPlaybackStatus::Playing)?;
        println!("fake session playing, Ctrl+C to stop");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
}
