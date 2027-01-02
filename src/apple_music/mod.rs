// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple Music: browse, search and play of the catalog and of the library of the user, with a
//! `MusicKit` developer token and the Music User Token of a sign-in.
//!
//! - [`api`]: the HTTPS client, the requests and the answers of the Apple Music API.
//! - [`browse`]: the pages of browse and search, the song read of a play, and the requests that
//!   they need.
//! - [`ids`]: the media ids.
//! - [`play`]: the play of an Apple Music id on the Apple TV.
//! - [`qr`]: the QR code of the address of the sign-in page, as a PNG image.
//! - [`sign_in`]: the sign-in page for the Music User Token.
//! - [`token`]: the two tokens and the file of the developer token.

pub mod api;
pub mod browse;
#[cfg(test)]
pub(crate) mod fake;
pub mod ids;
pub mod play;
pub mod qr;
pub mod sign_in;
pub mod token;

use api::{Api, ClientError, Storefront};
use log::error;
use token::DeveloperToken;
use tokio::sync::watch;

/// The parts of Apple Music that the device actors share.
#[derive(Debug, Clone)]
pub struct AppleMusic {
    /// `None` when the HTTPS client could not be built: the driver runs without Apple Music.
    pub api: Option<Api>,
    /// The languages of the Remotes, for the storefront of the catalog without a sign-in.
    pub languages: Languages,
}

/// The API at [`api::BASE_URL`] with `client`. Without a client, an error is logged and the
/// driver runs without Apple Music: `None`.
pub fn api_of(client: Result<reqwest::Client, ClientError>) -> Option<Api> {
    client
        .inspect_err(|e| error!("Apple Music is off: the HTTPS client cannot be built: {e}"))
        .ok()
        .map(|client| Api::new(client, api::BASE_URL))
}

impl AppleMusic {
    /// Apple Music with `api`, which is `None` without an HTTPS client.
    pub const fn new(api: Option<Api>, languages: Languages) -> Self {
        Self { api, languages }
    }

    /// The developer token as the device actors see it: `tokens`, or never a token without a
    /// client. So without a client, browse and the search features are as without a token.
    pub fn tokens(
        &self,
        tokens: watch::Receiver<Option<DeveloperToken>>,
    ) -> watch::Receiver<Option<DeveloperToken>> {
        if self.api.is_some() {
            tokens
        } else {
            watch::channel(None).1
        }
    }
}

/// Where the languages of the Remotes come from.
#[derive(Debug, Clone)]
pub enum Languages {
    /// The Remotes that are connected to the driver.
    Remotes(ucr_integration::Remotes),
    /// One language, or none, for the tests.
    #[cfg(test)]
    Fixed(Option<&'static str>),
}

impl Languages {
    /// The storefront of the language of the first Remote that reports one, see
    /// [`Storefront::of_language`]. [`Storefront::DEFAULT`] without one.
    pub fn storefront(&self) -> Storefront {
        match self {
            Self::Remotes(remotes) => remotes
                .get()
                .iter()
                .find_map(|r| r.language.as_deref())
                .map_or(Storefront::DEFAULT, Storefront::of_language),
            #[cfg(test)]
            Self::Fixed(language) => language.map_or(Storefront::DEFAULT, Storefront::of_language),
        }
    }
}

/// The `ring` crypto provider of rustls.
#[expect(
    deprecated,
    reason = "rustls marks the ring provider as deprecated: it has no post-quantum key exchange"
)]
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Install the `ring` crypto provider of rustls as the default of the process, so that a
/// library feature that needs a provider finds it. Call it before the library starts. A provider
/// that is installed already stays.
pub fn install_crypto_provider() {
    if crypto_provider().install_default().is_err() {
        log::debug!("A crypto provider of rustls is installed already");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The client builds after the install, and a second install changes nothing.
    #[test]
    fn the_client_builds_after_the_install() {
        install_crypto_provider();
        install_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        api::client().expect("client");
    }

    /// The storefront of the first Remote language, and `us` without a Remote.
    #[test]
    fn the_storefront_of_the_languages() {
        let context = ucr_integration::setup::SetupScript::new().context();
        let no_remote = Languages::Remotes(context.integration().remotes());
        assert_eq!(Storefront::DEFAULT, no_remote.storefront());
        let swiss = Languages::Fixed(Some("de_CH"));
        assert_eq!(Storefront::parse("ch"), swiss.storefront());
        assert_eq!(
            Storefront::DEFAULT,
            Languages::Fixed(Some("en")).storefront()
        );
    }

    /// The test that runs in the child process of [`the_client_needs_no_ca_files`].
    const CHILD: &str = "apple_music::tests::the_client_builds_in_the_child";
    /// The environment variable that tells the child process to run.
    const CHILD_VAR: &str = "UC_TEST_APPLE_MUSIC_CHILD";

    /// Runs only in the child process of [`the_client_needs_no_ca_files`].
    #[test]
    #[ignore = "runs in the child process of the_client_needs_no_ca_files"]
    fn the_client_builds_in_the_child() {
        if std::env::var_os(CHILD_VAR).is_some() {
            install_crypto_provider();
            api::client().expect("client");
        }
    }

    /// The client builds without CA files, as in the Docker image: the child process gets
    /// `SSL_CERT_FILE` and `SSL_CERT_DIR` that point to an empty folder.
    #[test]
    fn the_client_needs_no_ca_files() {
        let empty = crate::config_store::tests::test_dir("am-no-ca-files");
        let exe = std::env::current_exe().expect("the test binary");
        let output = std::process::Command::new(exe)
            .args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env(CHILD_VAR, "1")
            .env("SSL_CERT_FILE", &empty)
            .env("SSL_CERT_DIR", &empty)
            .output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        // The child ran the test, and did not find it missing.
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        std::fs::remove_dir_all(&empty).expect("cleanup");
    }
}
