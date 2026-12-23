// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The way from the setup flow to the device manager: the start of a device without an actor
//! after a setup.

use tokio::sync::mpsc;

/// A request of the setup flow, see [`ManagerHost`].
#[derive(Debug, PartialEq, Eq)]
pub enum HostRequest {
    /// Start the device with this key again if it has no actor, see [`ManagerHost::start_again`].
    StartAgain(String),
}

/// The handle of the setup flow to the device manager.
#[derive(Debug, Clone)]
pub struct ManagerHost {
    requests: mpsc::UnboundedSender<HostRequest>,
}

/// The requests of a [`ManagerHost`], for the device manager.
#[derive(Debug)]
pub struct HostRequests {
    rx: mpsc::UnboundedReceiver<HostRequest>,
}

impl HostRequests {
    /// The next request. `None` when all hosts are gone.
    pub async fn next(&mut self) -> Option<HostRequest> {
        self.rx.recv().await
    }
}

/// A [`ManagerHost`] and the receiver of its requests. The queue has no limit: a setup sends a
/// few requests, and the library runs one setup at a time.
pub fn host() -> (ManagerHost, HostRequests) {
    let (requests, rx) = mpsc::unbounded_channel();
    (ManagerHost { requests }, HostRequests { rx })
}

impl ManagerHost {
    /// Ask the device manager to start the device with `key` again if it has no actor, see
    /// [`crate::panics`]. The setup sends it before the library stores the device: a device with
    /// an actor ignores it, and a changed configuration comes later from the store. The device
    /// also starts when nothing is stored after it, for example when the stored values are the
    /// same. A restore sends it for each device of the backup. Does not wait. Nothing happens if
    /// the manager has stopped.
    pub fn start_again(&self, key: &str) {
        let _ = self.requests.send(HostRequest::StartAgain(key.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request reaches the receiver with its key. A request after the device manager stopped
    /// is dropped.
    #[tokio::test]
    async fn a_start_request_has_the_key() {
        let (host, mut requests) = host();
        host.clone().start_again("A");
        assert_eq!(
            Some(HostRequest::StartAgain("A".into())),
            requests.next().await
        );
        drop(requests);
        host.start_again("A");
    }

    /// The requests end when each host is gone.
    #[tokio::test]
    async fn the_requests_end_without_a_host() {
        let (host, mut requests) = host();
        drop(host);
        assert_eq!(None, requests.next().await);
    }
}
