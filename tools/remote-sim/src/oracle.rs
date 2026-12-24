// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! A second connection to the Apple TV. It gives the values that the Apple TV has, to compare
//! them with the values that the driver shows.
//!
//! It uses its own pairing. With the credentials of the driver, the Apple TV closes the Companion
//! connection of the driver.

use crate::Fail;
use ratv::companion::{App, AttentionState, MediaControlFlags};
use ratv::discovery::{MDNS_PORT, ScanOptions, scan};
use ratv::mrp::{Command, NowPlaying, PlaybackState, RepeatMode, ShuffleMode, Volume};
use ratv::{AppleTv, ClientOptions, Credentials, Endpoints, ExposeSecret, PairOptions, Protocol};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

/// Client name shown on the Apple TV.
const NAME: &str = "remote-sim";

/// Text when the second connection has no MRP.
pub const NO_ORACLE_MRP: &str = "the second connection has no MRP";

/// Content that a check needs on the Apple TV. The order is used only to not ask again after a
/// decline: a check skips when the owner declined its content or an earlier variant.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Content {
    /// Something that plays and has a title. Before the first video check, the owner is asked for
    /// music with a next item, so that the checks up to `item_position` need no other content.
    /// After it, the owner is asked for a video.
    Playing,
    /// A video with artwork.
    Video,
    /// A movie with chapters and more than one audio or subtitle language.
    Movie,
}

impl Content {
    /// What the owner opens when the content is missing.
    pub const fn text(self) -> &'static str {
        match self {
            Self::Movie => "a movie with chapters and more than one audio or subtitle language",
            Self::Video => "a video with artwork",
            Self::Playing => "music with more than one song, for example an album in the Music app",
        }
    }

    /// End of the request to open the content.
    pub const fn start(self) -> &'static str {
        match self {
            Self::Playing => "and wait until it plays.",
            Self::Video | Self::Movie => "in the Apple TV app, start it and wait until it plays.",
        }
    }

    /// Start of the request to open the content, after a text that says what is wrong.
    pub const fn open(self) -> &'static str {
        match self {
            Self::Movie => "Open such a movie",
            Self::Video => "Open such a video",
            Self::Playing => "Start such music",
        }
    }
}

/// Shuffle and repeat modes as the Apple TV reports them.
pub type Modes = (Option<ShuffleMode>, Option<RepeatMode>);

pub struct Oracle {
    tv: AppleTv,
    pub apps: Vec<App>,
    /// For [`reopen_mrp`](Self::reopen_mrp).
    ep: Endpoints,
    credentials: Credentials,
}

/// Options of the second connection. Its skips stay skips while paused, so probes see what the
/// Apple TV does with them.
fn client_options() -> ClientOptions {
    let mut options = ClientOptions::default();
    options.name = NAME.into();
    options.seek_skips_while_paused = false;
    options
}

async fn endpoints(address: IpAddr) -> Result<Endpoints, Fail> {
    let mut options = ScanOptions::default();
    options.timeout = Duration::from_secs(3);
    options.targets = vec![SocketAddr::new(address, MDNS_PORT)];
    let devices = scan(&options).await?;
    let device = devices
        .iter()
        .find(|d| d.addresses.iter().any(|a| a.ip == address))
        .ok_or_else(|| Fail::new(format!("no Apple TV answers at {address}")))?;
    Ok(Endpoints::from(device))
}

/// Pair the test program with the Apple TV. The PIN is read from the terminal.
pub async fn pair(address: IpAddr, file: &Path) -> Result<(), Fail> {
    let ep = endpoints(address).await?;
    let mut options = PairOptions::default();
    options.name = NAME.into();
    let prompt = ratv::pair(&ep, &options).await?;
    crate::out("Type the PIN shown on the Apple TV and press Enter:");
    let mut pin = String::new();
    BufReader::new(tokio::io::stdin())
        .read_line(&mut pin)
        .await?;
    let credentials = prompt.finish(pin.trim()).await?;
    write_private(file, credentials.to_secret_string().expose_secret())?;
    crate::out(format_args!("Saved the pairing to {}", file.display()));
    Ok(())
}

/// Probe what tvOS does after a wrong PIN. It starts a pairing, sends a wrong PIN, and starts a
/// new pairing at once, again each second while the Apple TV refuses it, for up to 120 s. The
/// owner answers what the Apple TV shows. The new pairing is saved to `file`. Each line goes to
/// the terminal and to `results`.
pub async fn pin_retry(address: IpAddr, file: &Path, results: &Path) -> Result<(), Fail> {
    let mut lines = Vec::new();
    let mut log = |text: String| {
        crate::out(&text);
        lines.push(text);
    };
    let ep = endpoints(address).await?;
    let mut options = PairOptions::default();
    options.name = NAME.into();
    let start = std::time::Instant::now();
    let prompt = ratv::pair(&ep, &options).await?;
    let first = read_answer(
        "Type the PIN shown on the Apple TV and press Enter. It is not sent: the probe sends a \
         wrong PIN.",
    )
    .await?;
    log(format!("first PIN on the Apple TV: {first}"));
    let wrong = if first == "0000" { "1111" } else { "0000" };
    let sent = std::time::Instant::now();
    let error = match prompt.finish(wrong).await {
        Ok(_) => return Err(Fail::new(format!("the wrong PIN {wrong} paired"))),
        Err(e) => e,
    };
    log(format!(
        "wrong PIN {wrong}: answer after {} ms: {error} ({error:?})",
        sent.elapsed().as_millis()
    ));
    let screen = read_answer(
        "What does the Apple TV show now? Type p + Enter: the PIN screen is still there. \
         Type e + Enter: an error. Type g + Enter: the screen is gone. Or type other text + Enter.",
    )
    .await?;
    log(format!("Apple TV after the wrong PIN: {screen}"));
    let again = std::time::Instant::now();
    let mut tries = 0u32;
    let prompt = loop {
        tries += 1;
        match ratv::pair(&ep, &options).await {
            Ok(prompt) => break prompt,
            Err(e) if e.is_transient() && again.elapsed() < Duration::from_secs(120) => {
                log(format!(
                    "new pairing try {tries} after {} ms: {e} ({e:?})",
                    again.elapsed().as_millis()
                ));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => {
                log(format!("new pairing try {tries} failed: {e} ({e:?})"));
                write_results(results, &lines)?;
                return Err(e.into());
            }
        }
    };
    log(format!(
        "new pairing shows a PIN after {} ms and {tries} tries",
        again.elapsed().as_millis()
    ));
    let second =
        read_answer("Type the PIN shown on the Apple TV now and press Enter. It is sent.").await?;
    let same = if second == first { "the same" } else { "a new" };
    log(format!("second PIN: {second}: {same} PIN"));
    match prompt.finish(&second).await {
        Ok(credentials) => {
            write_private(file, credentials.to_secret_string().expose_secret())?;
            log(format!(
                "second PIN accepted, {} ms after the start; saved to {}",
                start.elapsed().as_millis(),
                file.display()
            ));
        }
        Err(e) => log(format!("second PIN refused: {e} ({e:?})")),
    }
    write_results(results, &lines)?;
    crate::out(format_args!("Results in {}", results.display()));
    Ok(())
}

/// One line from the terminal, without spaces at the ends, after `question`.
async fn read_answer(question: &str) -> Result<String, Fail> {
    crate::out(question);
    let mut line = String::new();
    BufReader::new(tokio::io::stdin())
        .read_line(&mut line)
        .await?;
    Ok(line.trim().to_owned())
}

fn write_results(file: &Path, lines: &[String]) -> Result<(), Fail> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, lines.join("\n") + "\n")?;
    Ok(())
}

/// Write a file that only the owner can read and write. On unix a new file is made with mode
/// 600, and a file that is there gets mode 600 before the text is written.
pub fn write_private(file: &Path, text: &str) -> Result<(), Fail> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(file)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(text.as_bytes())?;
    Ok(())
}

/// True if `state` shows that an item plays: playing, paused, interrupted or seeking.
pub const fn plays(state: Option<PlaybackState>) -> bool {
    matches!(
        state,
        Some(
            PlaybackState::Playing
                | PlaybackState::Paused
                | PlaybackState::Interrupted
                | PlaybackState::Seeking
        )
    )
}

impl Oracle {
    pub async fn connect(address: IpAddr, file: &Path) -> Result<Self, Fail> {
        let text = tokio::fs::read_to_string(file).await.map_err(|e| {
            Fail::new(format!(
                "no pairing in {} ({e}), run `remote-sim pair <address>` first",
                file.display()
            ))
        })?;
        let credentials: Credentials = text
            .trim()
            .parse()
            .map_err(|_| Fail::new(format!("invalid pairing in {}", file.display())))?;
        let ep = endpoints(address).await?;
        let tv = AppleTv::connect(&ep, &credentials, &client_options())
            .await
            .map_err(|e| {
                if e.is_auth() {
                    Fail::new(format!(
                        "{e}. The pairing in {} is not valid anymore: run `remote-sim pair \
                         <address>`",
                        file.display()
                    ))
                } else {
                    e.into()
                }
            })?;
        ensure_protocols(&tv)?;
        let apps = tv.apps().await?;
        Ok(Self {
            tv,
            apps,
            ep,
            credentials,
        })
    }

    /// Open MRP again after the Apple TV closed it, and Companion if it is closed. The open
    /// protocols stay. Fails if MRP is still closed after this.
    pub async fn reopen_mrp(&mut self) -> Result<(), Fail> {
        let new = self
            .tv
            .connect_missing(&self.ep, &self.credentials, &client_options())
            .await?;
        if let Some(tv) = new {
            self.tv = tv;
        }
        if self.has_mrp() {
            Ok(())
        } else {
            Err(Fail::new(NO_ORACLE_MRP))
        }
    }

    pub async fn close(&self) {
        let _ = self.tv.close().await;
    }

    pub async fn power(&self) -> Result<AttentionState, Fail> {
        let companion = self
            .tv
            .companion()
            .ok_or_else(|| Fail::new("no Companion connection"))?;
        Ok(companion.power_state().await?)
    }

    /// Open `url` on the Apple TV over Companion.
    pub async fn open_url(&self, url: &str) -> Result<(), ratv::Error> {
        self.tv.open_url(url).await
    }

    /// Send a key up of `key` with no key down before it, over the protocol that is open.
    pub async fn key_up(&self, key: ratv::Key) -> Result<(), ratv::Error> {
        self.tv.key(key, false).await
    }

    /// Send the end of a fast forward (`rewind` false) or of a rewind, with no begin before it.
    pub async fn seek_end(&self, rewind: bool) -> Result<(), ratv::Error> {
        if rewind {
            self.tv.end_rewind().await
        } else {
            self.tv.end_fast_forward().await
        }
    }

    /// Power state from the Companion events, without a request. Unknown without Companion. Can
    /// be old: [`power`](Self::power) asks the Apple TV.
    pub fn last_power_state(&self) -> AttentionState {
        self.tv.last_power_state()
    }

    /// Send speech to Siri over this connection, not through the driver, like the `remote`
    /// example of ratv: Companion if it is open, else MRP. One chunk of 100 ms every 100 ms.
    /// Returns the protocol and the number of samples pushed to ratv (ratv may still hold up to
    /// about 100 ms of it). Fewer than in `pcm` means that a Menu key press ended Siri first.
    /// The error has `true` if audio was sent: Siri counts as started then.
    pub async fn ask_siri(
        &self,
        pcm: &[i16],
    ) -> Result<(&'static str, usize), (ratv::Error, bool)> {
        let mut siri = self.tv.start_siri().await.map_err(|e| (e, false))?;
        let protocol = match siri {
            ratv::Siri::Companion(_) => "Companion",
            ratv::Siri::Mrp(_) => "MRP",
            _ => "unknown",
        };
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let mut sent = 0;
        for chunk in pcm.chunks(1600) {
            tick.tick().await;
            if siri.ended() {
                break;
            }
            match siri.push_pcm(chunk).await {
                // ratv keeps the audio and sends it with the next chunk.
                Ok(()) | Err(ratv::Error::QueueFull) => {}
                Err(e) => return Err((e, sent > 0)),
            }
            sent += chunk.len();
        }
        siri.finish().await.map_err(|e| (e, sent > 0))?;
        Ok((protocol, sent))
    }

    /// True if Siri is on in the Apple TV settings. `None` if the Apple TV does not say.
    pub fn siri_enabled(&self) -> Option<bool> {
        self.tv.siri_enabled()
    }

    /// True if the Companion connection is open.
    pub fn has_companion(&self) -> bool {
        self.tv.is_open(Protocol::Companion)
    }

    /// True if the MRP connection is open.
    pub fn has_mrp(&self) -> bool {
        self.tv.is_open(Protocol::Mrp)
    }

    /// The values that need MRP. `None` while the MRP connection is closed.
    pub fn mrp(&self) -> Option<MrpView<'_>> {
        self.has_mrp().then_some(MrpView(self))
    }

    /// The media control flags from Companion. `None` if Companion does not say.
    pub fn media_flags(&self) -> Option<u32> {
        self.tv.media_controls().map(|f| f.0)
    }

    /// True if the Apple TV shows the Home Screen (no app shows a player) and nothing plays. The
    /// driver then clears an old paused item. False if Companion does not say. The media control
    /// flags and the playback state both come over Companion, so this needs no MRP.
    pub fn home_screen(&self) -> bool {
        self.tv
            .media_controls()
            .is_some_and(MediaControlFlags::is_empty)
            && self.tv.now_playing().borrow().state != Some(PlaybackState::Playing)
    }

    /// Name of the app with this bundle id.
    pub fn app_name(&self, bundle_id: &str) -> Option<&str> {
        self.apps
            .iter()
            .find(|a| a.bundle_id == bundle_id)
            .map(|a| a.name.as_str())
    }
}

/// The values of the second connection that need its MRP connection: now playing with the
/// playback state, the rate, the app, the item and the command list, and the volume. ratv gives
/// some of them over Companion too, but with fewer fields, and it keeps the last volume after MRP
/// closes. Only [`Oracle::mrp`] makes a view, and only while MRP is open, so a check cannot read
/// these values without a look at MRP. A view is for one read: get a new one after a wait.
#[derive(Clone, Copy)]
pub struct MrpView<'a>(&'a Oracle);

impl<'a> MrpView<'a> {
    /// The second connection of this view, for the values that do not need MRP.
    pub const fn oracle(self) -> &'a Oracle {
        self.0
    }

    /// A copy of now playing.
    pub fn now_playing(self) -> NowPlaying {
        self.0.tv.now_playing().borrow().clone()
    }

    /// Playback state, without a copy of now playing.
    pub fn playback_state(self) -> Option<PlaybackState> {
        self.0.tv.now_playing().borrow().state
    }

    /// Playback rate, without a copy of now playing.
    pub fn rate(self) -> Option<f32> {
        self.0.tv.now_playing().borrow().rate
    }

    /// Set the playback rate on the Apple TV, like the speed menu of the player.
    pub async fn set_rate(self, rate: f32) -> Result<(), ratv::Error> {
        self.0.tv.set_playback_rate(rate).await
    }

    /// Skip `seconds` forward, or back if negative, as the driver does for a skip command.
    pub async fn skip(self, seconds: f64) -> Result<(), ratv::Error> {
        self.0.tv.skip(seconds).await
    }

    /// Start playback.
    pub async fn play(self) -> Result<(), ratv::Error> {
        self.0.tv.play().await
    }

    /// Pause playback.
    pub async fn pause(self) -> Result<(), ratv::Error> {
        self.0.tv.pause().await
    }

    /// Skip `seconds` over Companion, not MRP. Fails without Companion.
    pub async fn companion_skip(self, seconds: f64) -> Result<(), ratv::Error> {
        let Some(c) = self.0.tv.companion() else {
            return Err(ratv::Error::Closed);
        };
        c.media(ratv::companion::MediaControl::SkipBy(seconds))
            .await
    }

    /// Press and release `key` over the protocol that ratv chooses.
    pub async fn press(self, key: ratv::Key) -> Result<(), ratv::Error> {
        self.0.tv.press(key).await
    }

    /// Seek to `position` in seconds.
    pub async fn seek(self, position: f64) -> Result<(), ratv::Error> {
        self.0.tv.seek(position).await
    }

    /// True if ratv sends `rate`: the app lists it and has the rate command enabled.
    pub fn accepts_rate(self, rate: f32) -> bool {
        self.0.tv.now_playing().borrow().accepts_rate(rate)
    }

    /// Normal playback speeds that the app lists. Empty if the app lists no normal speed other
    /// than 1.0.
    pub fn playback_speeds(self) -> Vec<f32> {
        self.0.tv.now_playing().borrow().playback_speeds()
    }

    /// Whether the app lists `command`, `None` without a command list. Without a copy of now
    /// playing.
    pub fn listed(self, command: Command) -> Option<bool> {
        self.0.tv.now_playing().borrow().listed(command)
    }

    /// Shuffle and repeat modes, without a copy of now playing.
    pub fn shuffle_repeat(self) -> Modes {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        (np.shuffle, np.repeat)
    }

    /// All rates that the app lists for the rate command, also scan rates.
    pub fn supported_rates(self) -> Vec<f32> {
        self.0.tv.now_playing().borrow().supported_rates.clone()
    }

    /// What the current item lacks for `need`. `None` if it has all of it.
    pub fn missing(self, need: Content) -> Option<String> {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        let mut out = Vec::new();
        if !plays(np.state) {
            out.push("nothing plays");
        }
        let item = np.title.as_deref().is_some_and(|t| !t.is_empty());
        if !item {
            out.push("no title");
        }
        match need {
            Content::Movie => {
                if np.chapters.is_empty() && np.chapter_count.unwrap_or(0) <= 0 {
                    out.push("no chapters");
                }
                // Auto is not a language.
                let subtitles = np
                    .subtitle_languages
                    .iter()
                    .filter(|o| !o.is_auto())
                    .count();
                if np.audio_languages.len() < 2 && subtitles < 2 {
                    out.push("less than 2 audio and less than 2 subtitle languages");
                }
                if np.is_live == Some(true) {
                    out.push("live content");
                }
            }
            Content::Video => {
                // The driver uses the artwork URL, the image data of Companion, or fetches the
                // image over MRP, also without an id.
                if np.artwork_id.is_none() && np.artwork_url.is_none() && np.artwork_data.is_none()
                {
                    out.push("no artwork");
                }
            }
            Content::Playing => {}
        }
        (!out.is_empty()).then(|| out.join(", "))
    }

    /// True if now playing has an item: item metadata, an artwork id, an artwork URL or image
    /// data. It needs MRP: Companion alone can have no title while an item plays. It does not
    /// copy now playing. The artwork rule of the driver uses fewer fields: it has no radio
    /// station, content id, artwork URL or image data.
    pub fn has_item(self) -> bool {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        let text = |v: &Option<String>| v.as_deref().is_some_and(|t| !t.is_empty());
        [
            &np.title,
            &np.subtitle,
            &np.artist,
            &np.album,
            &np.series_name,
            &np.radio_station,
            &np.content_identifier,
        ]
        .into_iter()
        .any(text)
            || np.artwork_id.is_some()
            || np.artwork_url.is_some()
            || np.artwork_data.is_some()
    }

    /// Number of audio and subtitle languages. It does not copy now playing. It needs MRP:
    /// Companion has no languages.
    pub fn language_counts(self) -> (usize, usize) {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        (np.audio_languages.len(), np.subtitle_languages.len())
    }

    /// True if the Apple TV sets the live flag. This is only the device flag, not the rule of
    /// the `is_live` sensor of the driver.
    pub fn is_live(self) -> bool {
        self.0.tv.now_playing().borrow().is_live == Some(true)
    }

    /// What plays now, for example `'Downsizing' (TV)`. `None` if nothing plays.
    pub fn now_text(self) -> Option<String> {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        if !plays(np.state) {
            return None;
        }
        let title = match np.title.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => format!("'{t}'"),
            None => "an item without a title".to_owned(),
        };
        Some(match np.app.as_deref().and_then(|b| self.0.app_name(b)) {
            Some(app) => format!("{title} ({app})"),
            None => title,
        })
    }

    /// Name of the app that plays now, with the state Playing. A paused item can be an old
    /// item of another app, for example Music after the TV app stopped. Without a copy.
    pub fn active_app(self) -> Option<&'a str> {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        if np.state != Some(PlaybackState::Playing) {
            return None;
        }
        self.0.app_name(np.app.as_deref()?)
    }

    /// Name of the app that plays, without a copy of now playing.
    pub fn playing_app(self) -> Option<&'a str> {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        self.0.app_name(np.app.as_deref()?)
    }

    /// App of now playing: its name, or the bundle id when the app list does not have it.
    pub fn app_text(self) -> Option<String> {
        let rx = self.0.tv.now_playing();
        let np = rx.borrow();
        let id = np.app.as_deref()?;
        Some(self.0.app_name(id).unwrap_or(id).to_owned())
    }

    /// Volume and mute state. After MRP closes, ratv keeps the last value.
    pub fn volume(self) -> Option<Volume> {
        self.0.tv.volume().map(|rx| rx.borrow().clone())
    }
}

fn ensure_protocols(tv: &AppleTv) -> Result<(), Fail> {
    match (tv.companion().is_some(), tv.mrp().is_some()) {
        (true, true) => Ok(()),
        (false, _) => Err(Fail::new("the second connection has no Companion")),
        (_, false) => Err(Fail::new(NO_ORACLE_MRP)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_private_sets_mode_600_also_for_a_file_that_is_there() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("remote-sim-private-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test folder");
        let mode = |file: &Path| {
            std::fs::metadata(file)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        let new = dir.join("new");
        assert!(write_private(&new, "a").is_ok());
        assert_eq!(0o600, mode(&new));
        let old = dir.join("old");
        std::fs::write(&old, "long old text").expect("write");
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).expect("mode");
        assert_eq!(0o644, mode(&old));
        assert!(write_private(&old, "b").is_ok());
        assert_eq!(0o600, mode(&old));
        assert_eq!("b", std::fs::read_to_string(&old).expect("read"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
