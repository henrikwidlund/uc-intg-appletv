// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The Apple Music actions of the setup menu: the page of the developer token, and the sign-in
//! of an Apple TV, which stores its Music User Token.
//!
//! Both actions are offered only when the driver has an HTTPS client for Apple Music. The
//! sign-in applies to each Apple TV while a developer token is stored, and without one only to an
//! Apple TV with a Music User Token, so that the sign-in can still be removed.

use super::parse_bool;
use crate::apple_music::api::{self, Api, ApiError, Auth, Storefront};
use crate::apple_music::qr;
use crate::apple_music::sign_in::{Limits, Settings, SignInError, SignInPage, texts};
use crate::apple_music::token::{self, DeveloperToken, TokenError};
use crate::config_store::DeviceConfig;
use crate::logging::RemoteText;
use log::{info, warn};
use std::path::PathBuf;
use tokio::sync::watch;
use tokio::time::Instant;
use ucr_integration::i18n::Catalog;
use ucr_integration::setup::{Confirmation, Field, Form, MenuAction, SetupError, SetupUi};

/// The menu action of the developer token page.
pub(super) const TOKEN_ACTION: &str = "apple_music_token";
/// The menu action of the sign-in.
pub(super) const SIGN_IN_ACTION: &str = "apple_music_sign_in";
/// The id of the developer token page.
const TOKEN_PAGE: &str = "apple_music_token";
/// The id of the page while the developer token is checked.
const TOKEN_CHECK_PAGE: &str = "apple_music_token_check";
/// The id of the page of a signed-in Apple TV.
const SIGNED_IN_PAGE: &str = "apple_music_signed_in";
/// The id of the page that waits for the sign-in.
const SIGN_IN_PAGE: &str = "apple_music_sign_in";
/// The field of the developer token.
pub(super) const TOKEN_FIELD: &str = "developer_token";
/// The checkbox that removes the developer token.
pub(super) const REMOVE_TOKEN: &str = "remove_token";
/// The checkbox that removes the sign-in of an Apple TV.
pub(super) const REMOVE_SIGN_IN: &str = "remove_sign_in";

/// The texts of the pages.
mod page_texts {
    pub const TOKEN_TITLE: &str = "Apple Music developer token";
    pub const TOKEN_NOTE: &str = "A MusicKit developer token of an Apple Developer account.";
    pub const TOKEN_STORED: &str = "A token is stored.";
    pub const TOKEN_LABEL: &str = "Developer token";
    pub const REMOVE_TOKEN: &str = "Remove the token";
    pub const TOKEN_CHECK: &str = "Checking the developer token";
    pub const SIGN_IN_TITLE: &str = "Sign in to Apple Music";
    pub const SIGNED_IN: &str = "This Apple TV is signed in to Apple Music.";
    pub const REMOVE_SIGN_IN: &str = "Remove the sign-in";
}

/// What the setup needs for Apple Music.
#[derive(Debug, Clone)]
pub struct MusicSetup {
    /// `None` without an HTTPS client: the menu has no Apple Music action.
    pub api: Option<Api>,
    /// The config folder, with the file of the developer token.
    pub dir: PathBuf,
    /// The developer token of the driver. The setup changes it, and the device actors follow it.
    pub tokens: watch::Sender<Option<DeveloperToken>>,
    /// The settings and the time limits of the sign-in page. `None`: the settings of the
    /// environment at each sign-in, and [`Limits::DEFAULT`].
    pub sign_in: Option<(Settings, Limits)>,
}

impl MusicSetup {
    /// The setup with the settings of the environment at each sign-in.
    pub const fn new(
        api: Option<Api>,
        dir: PathBuf,
        tokens: watch::Sender<Option<DeveloperToken>>,
    ) -> Self {
        Self {
            api,
            dir,
            tokens,
            sign_in: None,
        }
    }

    /// A developer token is stored.
    fn has_token(&self) -> bool {
        self.tokens.borrow().is_some()
    }

    /// The Apple Music actions of the menu. The library leaves out the sign-in when it applies
    /// to no device, see [`Self::sign_in_applies`].
    pub(super) fn menu_actions(&self, actions: &mut Vec<MenuAction>) {
        if self.api.is_none() {
            return;
        }
        actions.push(MenuAction::new(TOKEN_ACTION, page_texts::TOKEN_TITLE).advanced());
        actions.push(MenuAction::for_device(
            SIGN_IN_ACTION,
            page_texts::SIGN_IN_TITLE,
        ));
    }

    /// The sign-in applies to `cfg` while a developer token is stored, or while `cfg` has a
    /// Music User Token, which it can then only remove.
    pub(super) fn sign_in_applies(&self, cfg: &DeviceConfig) -> bool {
        self.has_token() || cfg.apple_music_user_token.is_some()
    }

    /// The developer token page. An entered token is checked with the storefront `us` and
    /// stored. A field that is empty after the trim of the token keeps the stored token. The
    /// checkbox removes the stored token, also when a token is entered. A token that cannot be
    /// used, or that Apple does not accept, shows the page again with why.
    pub(super) async fn token_page(&self, ui: &mut SetupUi) -> Result<(), SetupError> {
        let api = self.api.clone().ok_or_else(SetupError::not_supported)?;
        let stored = self.has_token();
        let mut values = ui.ask(token_form(stored)).await?;
        loop {
            if stored && parse_bool(values.get(REMOVE_TOKEN), false) {
                token::remove(&self.dir).await.map_err(not_stored)?;
                self.tokens.send_replace(None);
                info!("The Apple Music developer token is removed");
                return Ok(());
            }
            let text = values.get(TOKEN_FIELD).unwrap_or_default();
            if token::trimmed(text).is_empty() {
                return Ok(());
            }
            let problem = match DeveloperToken::parse(text) {
                Ok(token) => match self.check(ui, &api, &token).await? {
                    Ok(()) => {
                        token::store(&self.dir, &token).await.map_err(not_stored)?;
                        self.tokens.send_replace(Some(token));
                        info!("The Apple Music developer token is stored");
                        return Ok(());
                    }
                    Err(text) => text,
                },
                Err(TokenError::TooLong) => texts::TOO_LONG,
                Err(_) => texts::CHARACTERS,
            };
            info!("The Apple Music developer token is not stored: {problem}");
            values = ui.ask_again(problem).await?;
        }
    }

    /// Read the storefront `us` with `token`, while a page shows. The error is the text for the
    /// page.
    async fn check(
        &self,
        ui: &mut SetupUi,
        api: &Api,
        token: &DeveloperToken,
    ) -> Result<Result<(), &'static str>, SetupError> {
        let request = api::storefront_check(Storefront::DEFAULT);
        let auth = Auth {
            developer: token.clone(),
            user: None,
        };
        let deadline = Instant::now() + api::DEADLINE;
        let page = Confirmation::new(page_texts::TOKEN_CHECK).id(TOKEN_CHECK_PAGE);
        let checked = ui
            .wait_for(page, api.get(&request, &auth, deadline))
            .await?;
        Ok(checked.map(|_| ()).map_err(|failed| match failed.error {
            ApiError::DeveloperToken | ApiError::Status(403) => {
                warn!("Apple Music refused the developer token: {failed}");
                texts::DEVELOPER_REFUSED
            }
            _ => {
                warn!("The Apple Music developer token could not be checked: {failed}");
                texts::UNREACHABLE
            }
        }))
    }

    /// The sign-in of the Apple TV of `cfg`: returns `cfg` with the new Music User Token, or
    /// without a token when the user removes the sign-in. While `cfg` has a token, a page with the
    /// checkbox [`REMOVE_SIGN_IN`] comes first. Without a developer token only that page shows:
    /// without the checkbox, `cfg` is returned as it is.
    pub(super) async fn sign_in(
        &self,
        ui: &mut SetupUi,
        mut cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let Some(api) = self.api.clone() else {
            return Err(SetupError::not_supported());
        };
        let developer = self.tokens.borrow().clone();
        if developer.is_none() && cfg.apple_music_user_token.is_none() {
            return Err(SetupError::not_supported());
        }
        if cfg.apple_music_user_token.is_some() {
            let values = ui.ask(signed_in_form()).await?;
            if parse_bool(values.get(REMOVE_SIGN_IN), false) {
                cfg.apple_music_user_token = None;
                info!(
                    "[{}] The Apple Music sign-in is removed",
                    RemoteText(&cfg.name)
                );
                return Ok(cfg);
            }
        }
        let Some(developer) = developer else {
            return Ok(cfg);
        };
        let (settings, limits) = self
            .sign_in
            .clone()
            .unwrap_or_else(|| (Settings::from_env(), Limits::DEFAULT));
        let failed = |e: SignInError| {
            warn!(
                "[{}] The Apple Music sign-in failed: {e}",
                RemoteText(&cfg.name)
            );
            sign_in_error(e)
        };
        let page = SignInPage::open(&settings, cfg.address)
            .await
            .map_err(failed)?;
        let wait = Confirmation::new(page_texts::SIGN_IN_TITLE)
            .id(SIGN_IN_PAGE)
            .message(sign_in_text(page.address()));
        let wait = match qr::png_base64(page.address()) {
            Some(image) => wait.image(image),
            None => wait,
        };
        let token = ui
            .wait_for(wait, page.run(api, developer, limits))
            .await?
            .map_err(failed)?;
        info!("[{}] Signed in to Apple Music", RemoteText(&cfg.name));
        cfg.apple_music_user_token = Some(token);
        Ok(cfg)
    }
}

/// The text of the page that waits for the sign-in on `address`.
pub(super) fn sign_in_text(address: &str) -> String {
    format!(
        "Open {address} on a computer or a phone in the same network, and sign in with the Apple \
         ID of the Apple TV."
    )
}

/// The developer token page. `stored`: a token is stored.
pub(super) fn token_form(stored: bool) -> Form {
    let form = Form::new(page_texts::TOKEN_TITLE)
        .id(TOKEN_PAGE)
        .field(Field::label("info", "Note", page_texts::TOKEN_NOTE));
    let form = if stored {
        form.field(Field::label(
            "stored",
            page_texts::TOKEN_LABEL,
            page_texts::TOKEN_STORED,
        ))
    } else {
        form
    };
    let form = form.field(Field::password(TOKEN_FIELD, page_texts::TOKEN_LABEL));
    if stored {
        form.field(Field::checkbox(
            REMOVE_TOKEN,
            page_texts::REMOVE_TOKEN,
            false,
        ))
    } else {
        form
    }
}

/// The page of an Apple TV that is signed in.
pub(super) fn signed_in_form() -> Form {
    Form::new(page_texts::SIGN_IN_TITLE)
        .id(SIGNED_IN_PAGE)
        .field(Field::label("info", "Note", page_texts::SIGNED_IN))
        .field(Field::checkbox(
            REMOVE_SIGN_IN,
            page_texts::REMOVE_SIGN_IN,
            false,
        ))
}

/// The setup error of a failed write or delete of the file of the developer token: the store
/// error of the library.
fn not_stored(e: ucr_integration::config::ConfigError) -> SetupError {
    warn!("The Apple Music developer token cannot be stored: {e}");
    SetupError::other(Catalog::library().text("setup.devices.error.not_stored"))
}

/// The setup error of a sign-in that ended without a token, with its kind and text.
pub(super) fn sign_in_error(e: SignInError) -> SetupError {
    match e {
        SignInError::Port(port) => SetupError::other(format!(
            "The sign-in page could not be started on port {port}."
        )),
        SignInError::NoAddress => SetupError::other(texts::NO_ADDRESS),
        SignInError::Random => SetupError::other(Catalog::library().text("setup.error.unexpected")),
        SignInError::TimedOut => SetupError::timeout(texts::TIMED_OUT),
        SignInError::Check(ApiError::UserToken) => SetupError::authorization(texts::USER_REFUSED),
        SignInError::Check(ApiError::DeveloperToken) => {
            SetupError::authorization(texts::DEVELOPER_REFUSED)
        }
        SignInError::Check(_) => SetupError::connection_refused(texts::UNREACHABLE),
    }
}
