// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The Apple Music action of the setup menu: it turns Apple Music on with the developer token of
//! the web player, and stores the Music User Token that the user enters for an Apple TV. It is
//! offered only when the driver has an HTTPS client for Apple Music.

use super::parse_bool;
use crate::apple_music::api::{self, Api, ApiError, Auth, Storefront};
use crate::apple_music::token::{self, DeveloperToken, MusicUserToken, TokenError};
use crate::apple_music::web_player;
use crate::config_store::DeviceConfig;
use crate::logging::RemoteText;
use log::{info, warn};
use std::path::PathBuf;
use tokio::sync::watch;
use tokio::time::Instant;
use ucr_integration::i18n::Catalog;
use ucr_integration::setup::{Confirmation, Field, Form, MenuAction, SetupError, SetupUi};

/// The menu action of Apple Music.
pub(super) const ACTION: &str = "apple_music";
/// The id of the page.
const PAGE: &str = "apple_music";
/// The id of the page while the tokens are checked.
const CHECK_PAGE: &str = "apple_music_check";
/// The checkbox that turns Apple Music on or off.
pub(super) const ENABLED: &str = "enabled";
/// The field of the Music User Token.
pub(super) const USER_TOKEN_FIELD: &str = "media_user_token";
/// The checkbox that removes the Music User Token of an Apple TV.
pub(super) const REMOVE_USER_TOKEN: &str = "remove_user_token";

/// The texts of the pages.
pub(super) mod texts {
    pub const TITLE: &str = "Apple Music";
    pub const NOTE: &str = "Browse, search and play music without an additional app on \
        the Apple TV.\n\nOnly your own library requires a media \
        user token. The field can be left blank.";
    pub const STEPS_LABEL: &str = "How to get the media user token";
    pub const STEPS: &str = "1. Open [music.apple.com](https://music.apple.com) in a \
        browser on a computer and sign in.\n\
        2. Open the developer tools: F12, or Cmd+Option+I on a Mac.\n\
        3. Chrome, Edge: _Application_ tab. Firefox, Safari: _Storage_ tab.\n\
        4. Select _Cookies_, music.apple.com, and copy the value of **media-user-token**.\n\
        5. Paste it in the field below. Keep it secret: it gives access to your library.";
    pub const ENABLED: &str = "Enable Apple Music (for all Apple TVs)";
    pub const USER_TOKEN_LABEL: &str = "Media user token (for your library)";
    pub const STORED: &str = "A media user token is stored for this Apple TV.";
    pub const REMOVE_USER_TOKEN: &str = "Remove the media user token";
    pub const CHECK: &str = "Checking Apple Music";
    pub const USER_REFUSED: &str = "Apple Music did not accept the media user token.";
    pub const DEVELOPER_REFUSED: &str = "Apple Music did not accept the token of the web player.";
    pub const UNREACHABLE: &str = "Apple Music could not be reached.";
    pub const CHARACTERS: &str = "The token has characters that are not allowed.";
    pub const TOO_LONG: &str = "The token is too long (4096 characters at most).";
}

/// What the setup needs for Apple Music.
#[derive(Debug, Clone)]
pub struct MusicSetup {
    /// `None` without an HTTPS client: the menu has no Apple Music.
    pub api: Option<Api>,
    /// The config folder, with the file of the developer token.
    pub dir: PathBuf,
    /// The developer token of the driver. The setup changes it, and the device actors follow it.
    pub tokens: watch::Sender<Option<DeveloperToken>>,
}

impl MusicSetup {
    /// The setup with these parts.
    pub const fn new(
        api: Option<Api>,
        dir: PathBuf,
        tokens: watch::Sender<Option<DeveloperToken>>,
    ) -> Self {
        Self { api, dir, tokens }
    }

    /// The stored developer token, if it is the one of the web player.
    fn web_player_token(&self) -> Option<DeveloperToken> {
        let token = self.tokens.borrow().clone();
        token.filter(|t| t.web_player_end().is_some())
    }

    /// Store `token` in the file and for the device actors, or remove the stored one.
    async fn set_token(&self, api: &Api, token: Option<DeveloperToken>) -> Result<(), SetupError> {
        let _writes = api.lock_token().await;
        match &token {
            Some(token) => token::store(&self.dir, token).await,
            None => token::remove(&self.dir).await,
        }
        .map_err(not_stored)?;
        self.tokens.send_replace(token);
        Ok(())
    }

    /// The Apple Music action of the menu.
    pub(super) fn menu_actions(&self, actions: &mut Vec<MenuAction>) {
        if self.api.is_some() {
            actions.push(MenuAction::for_device(ACTION, texts::TITLE));
        }
    }

    /// The Apple Music page for the Apple TV of `cfg`. It loads and stores the developer
    /// token of the web player, for all Apple TVs, and returns `cfg` with the entered Music User
    /// Token after a check with Apple. An empty field keeps the token of `cfg`, and a checkbox
    /// removes it. An entered token turns it on also without the
    /// checkbox [`ENABLED`]. Without both, the token of the web player is
    /// removed and `cfg` stays. A problem shows the page again.
    pub(super) async fn page(
        &self,
        ui: &mut SetupUi,
        mut cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let api = self.api.clone().ok_or_else(SetupError::not_supported)?;
        let signed_in = cfg.apple_music_user_token.is_some();
        let mut values = ui.ask(form(signed_in)).await?;
        loop {
            let text = values.get(USER_TOKEN_FIELD).unwrap_or_default();
            let entered = !token::trimmed(text).is_empty();
            if !entered && !parse_bool(values.get(ENABLED), false) {
                if self.tokens.borrow().is_some() {
                    self.set_token(&api, None).await?;
                    info!("Apple Music with the web player is off");
                }
                return Ok(cfg);
            }
            let user = if entered {
                MusicUserToken::parse(text).map(Some)
            } else {
                Ok(None)
            };
            let problem = match user {
                Ok(user) => {
                    let page = Confirmation::new(texts::CHECK).id(CHECK_PAGE);
                    let check = check_web_player(&api, self.web_player_token(), user.clone());
                    match ui.wait_for(page, check).await? {
                        Ok(developer) => {
                            self.set_token(&api, Some(developer)).await?;
                            if user.is_some() {
                                cfg.apple_music_user_token = user;
                            } else if signed_in && parse_bool(values.get(REMOVE_USER_TOKEN), false)
                            {
                                cfg.apple_music_user_token = None;
                            }
                            info!(
                                "[{}] Apple Music with the web player is on, {}",
                                RemoteText(&cfg.name),
                                if cfg.apple_music_user_token.is_some() {
                                    "with the library"
                                } else {
                                    "without the library"
                                }
                            );
                            return Ok(cfg);
                        }
                        Err(text) => text,
                    }
                }
                Err(TokenError::TooLong) => texts::TOO_LONG,
                Err(_) => texts::CHARACTERS,
            };
            values = ui.ask_again(problem).await?;
        }
    }
}

/// The developer token of the web player, `stored` or loaded, after a request to Apple with it
/// and with `user`. A stored token that Apple refuses is loaded again. The error is the text for
/// the page.
async fn check_web_player(
    api: &Api,
    stored: Option<DeveloperToken>,
    user: Option<MusicUserToken>,
) -> Result<DeveloperToken, &'static str> {
    let request = if user.is_some() {
        api::account_storefront()
    } else {
        api::storefront_check(Storefront::DEFAULT)
    };
    let mut stored = stored;
    loop {
        let old = stored.take();
        let again = old.is_some();
        let developer = match old {
            Some(token) => token,
            None => web_player::load(api).await.map_err(|e| {
                warn!("The Apple Music web player token is not loaded: {e}");
                texts::UNREACHABLE
            })?,
        };
        let auth = Auth {
            developer,
            user: user.clone(),
        };
        let Err(failed) = api
            .get(&request, &auth, Instant::now() + api::DEADLINE)
            .await
        else {
            return Ok(auth.developer);
        };
        warn!("Apple Music with the web player failed the check: {failed}");
        return Err(match failed.error {
            ApiError::DeveloperToken if again => continue,
            ApiError::DeveloperToken => texts::DEVELOPER_REFUSED,
            ApiError::UserToken => texts::USER_REFUSED,
            _ => texts::UNREACHABLE,
        });
    }
}

/// The Apple Music page. `signed_in`: the Apple TV has a Music User Token.
pub(super) fn form(signed_in: bool) -> Form {
    let form = Form::new(texts::TITLE)
        .id(PAGE)
        .field(Field::label("info", "Note", texts::NOTE))
        .field(Field::checkbox(ENABLED, texts::ENABLED, true))
        .field(Field::label("steps", texts::STEPS_LABEL, texts::STEPS))
        .field(Field::password(USER_TOKEN_FIELD, texts::USER_TOKEN_LABEL));
    if signed_in {
        form.field(Field::label("stored", "Library", texts::STORED))
            .field(Field::checkbox(
                REMOVE_USER_TOKEN,
                texts::REMOVE_USER_TOKEN,
                false,
            ))
    } else {
        form
    }
}

/// The setup error of a failed write or delete of the file of the developer token: the store
/// error of the library.
fn not_stored(e: ucr_integration::config::ConfigError) -> SetupError {
    warn!("The Apple Music developer token cannot be stored: {e}");
    SetupError::other(Catalog::library().text("setup.devices.error.not_stored"))
}
