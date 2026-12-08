//! Device and system APIs behind an embedder permission grant.
//!
//! Spec: Aux Engine SPEC §17. Geolocation, clipboard, wake lock, web share,
//! and badging do not return device data until the embedder grants that
//! origin. A denied permission stays denied. Clipboard text and the geolocation
//! fix come from the embedder, not from a baked-in sample. Web Share also
//! requires transient user activation and an `https` URL when a URL is shared.

use std::collections::BTreeMap;
use std::fmt;

/// A device capability gated by permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceKind {
    /// Geolocation.
    Geolocation,
    /// Async clipboard read.
    ClipboardRead,
    /// Async clipboard write.
    ClipboardWrite,
    /// Screen wake lock.
    WakeLock,
    /// Web Share.
    Share,
    /// App badge.
    Badging,
}

/// Permission state for one origin and [`DeviceKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// No decision yet.
    Prompt,
    /// The embedder granted the capability.
    Granted,
    /// The embedder denied the capability.
    Denied,
}

/// Failure of a device call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceError {
    /// The origin is not allowed to ask.
    InvalidOrigin,
    /// The embedder has not granted this capability, or share lacks activation.
    NotAllowed,
    /// The embedder has no geolocation fix.
    PositionUnavailable,
    /// The badge or share payload is invalid.
    InvalidState,
}

impl fmt::Display for DeviceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidOrigin => "device origin is not allowed",
            Self::NotAllowed => "device permission is not granted",
            Self::PositionUnavailable => "geolocation fix is unavailable",
            Self::InvalidState => "device request payload is invalid",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for DeviceError {}

/// Embedder geolocation fix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoFix {
    /// Latitude in degrees.
    pub latitude: f64,
    /// Longitude in degrees.
    pub longitude: f64,
    /// Accuracy in meters. Must be finite and non-negative.
    pub accuracy: f64,
}

/// Data the user asked to share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareData {
    /// Optional title.
    pub title: Option<String>,
    /// Optional text.
    pub text: Option<String>,
    /// Optional URL. When present it must be `https` or `http://localhost`.
    pub url: Option<String>,
}

/// One origin's device permissions and embedder-supplied inputs.
#[derive(Debug, Default)]
pub struct DeviceBroker {
    permissions: BTreeMap<(String, DeviceKind), PermissionState>,
    clipboard: String,
    fix: Option<GeoFix>,
    wake_locks: BTreeMap<String, u64>,
    next_lock: u64,
    badges: BTreeMap<String, u64>,
    shares: Vec<(String, ShareData)>,
}

impl DeviceBroker {
    /// Broker with no grants and an empty clipboard.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The embedder replaces the system clipboard text.
    pub fn set_clipboard(&mut self, text: &str) {
        text.clone_into(&mut self.clipboard);
    }

    /// The embedder publishes the current geolocation fix.
    ///
    /// # Errors
    /// Returns [`DeviceError::InvalidState`] when a coordinate or the accuracy is not finite,
    /// or the accuracy is negative.
    pub fn set_geolocation(&mut self, fix: GeoFix) -> Result<(), DeviceError> {
        if !fix.latitude.is_finite()
            || !fix.longitude.is_finite()
            || !fix.accuracy.is_finite()
            || fix.accuracy < 0.0
        {
            return Err(DeviceError::InvalidState);
        }
        self.fix = Some(fix);
        Ok(())
    }

    /// Permission state. An origin that has never been asked is [`PermissionState::Prompt`].
    ///
    /// # Errors
    /// Returns [`DeviceError::InvalidOrigin`] when `origin` is not allowed.
    pub fn permission(
        &self,
        origin: &str,
        kind: DeviceKind,
    ) -> Result<PermissionState, DeviceError> {
        require_origin(origin)?;
        Ok(self
            .permissions
            .get(&(origin.to_owned(), kind))
            .copied()
            .unwrap_or(PermissionState::Prompt))
    }

    /// Records an embedder grant.
    ///
    /// # Errors
    /// Returns [`DeviceError::InvalidOrigin`] when `origin` is not allowed.
    pub fn grant(&mut self, origin: &str, kind: DeviceKind) -> Result<(), DeviceError> {
        require_origin(origin)?;
        self.permissions
            .insert((origin.to_owned(), kind), PermissionState::Granted);
        Ok(())
    }

    /// Records an embedder denial.
    ///
    /// # Errors
    /// Returns [`DeviceError::InvalidOrigin`] when `origin` is not allowed.
    pub fn deny(&mut self, origin: &str, kind: DeviceKind) -> Result<(), DeviceError> {
        require_origin(origin)?;
        self.permissions
            .insert((origin.to_owned(), kind), PermissionState::Denied);
        Ok(())
    }

    /// `Geolocation.getCurrentPosition`.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] before a grant, without reading the fix.
    /// Returns [`DeviceError::PositionUnavailable`] when the embedder has no fix.
    pub fn current_position(&self, origin: &str) -> Result<GeoFix, DeviceError> {
        self.require_grant(origin, DeviceKind::Geolocation)?;
        self.fix.ok_or(DeviceError::PositionUnavailable)
    }

    /// Async clipboard read.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] before a read grant. The clipboard text is not returned.
    pub fn read_clipboard(&self, origin: &str) -> Result<String, DeviceError> {
        self.require_grant(origin, DeviceKind::ClipboardRead)?;
        Ok(self.clipboard.clone())
    }

    /// Async clipboard write.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] before a write grant. The clipboard is unchanged.
    pub fn write_clipboard(&mut self, origin: &str, text: &str) -> Result<(), DeviceError> {
        self.require_grant(origin, DeviceKind::ClipboardWrite)?;
        text.clone_into(&mut self.clipboard);
        Ok(())
    }

    /// Requests a screen wake lock and returns its id.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] before a wake-lock grant.
    pub fn request_wake_lock(&mut self, origin: &str) -> Result<u64, DeviceError> {
        self.require_grant(origin, DeviceKind::WakeLock)?;
        self.next_lock = self.next_lock.saturating_add(1);
        let id = self.next_lock;
        self.wake_locks.insert(origin.to_owned(), id);
        Ok(id)
    }

    /// Releases the origin's wake lock. Releasing twice is a no-op.
    pub fn release_wake_lock(&mut self, origin: &str) {
        self.wake_locks.remove(origin);
    }

    /// Whether `origin` holds a wake lock.
    #[must_use]
    pub fn wake_lock_held(&self, origin: &str) -> bool {
        self.wake_locks.contains_key(origin)
    }

    /// `navigator.share`.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] without a grant or without transient activation.
    /// Returns [`DeviceError::InvalidState`] when every field is empty or the URL is not allowed.
    pub fn share(
        &mut self,
        origin: &str,
        data: ShareData,
        user_activation: bool,
    ) -> Result<(), DeviceError> {
        self.require_grant(origin, DeviceKind::Share)?;
        if !user_activation {
            return Err(DeviceError::NotAllowed);
        }
        if data.title.is_none() && data.text.is_none() && data.url.is_none() {
            return Err(DeviceError::InvalidState);
        }
        if let Some(url) = &data.url
            && !shareable_url(url)
        {
            return Err(DeviceError::InvalidState);
        }
        self.shares.push((origin.to_owned(), data));
        Ok(())
    }

    /// Shares accepted for `origin`.
    #[must_use]
    pub fn shares_for(&self, origin: &str) -> Vec<&ShareData> {
        self.shares
            .iter()
            .filter(|(shared, _)| shared == origin)
            .map(|(_, data)| data)
            .collect()
    }

    /// Sets the app badge. `None` clears it.
    ///
    /// # Errors
    /// Returns [`DeviceError::NotAllowed`] before a badging grant.
    pub fn set_badge(&mut self, origin: &str, value: Option<u64>) -> Result<(), DeviceError> {
        self.require_grant(origin, DeviceKind::Badging)?;
        match value {
            Some(count) => {
                self.badges.insert(origin.to_owned(), count);
            }
            None => {
                self.badges.remove(origin);
            }
        }
        Ok(())
    }

    /// The origin's badge, if one is set.
    #[must_use]
    pub fn badge(&self, origin: &str) -> Option<u64> {
        self.badges.get(origin).copied()
    }

    fn require_grant(&self, origin: &str, kind: DeviceKind) -> Result<(), DeviceError> {
        require_origin(origin)?;
        match self.permission(origin, kind)? {
            PermissionState::Granted => Ok(()),
            PermissionState::Prompt | PermissionState::Denied => Err(DeviceError::NotAllowed),
        }
    }
}

fn require_origin(origin: &str) -> Result<(), DeviceError> {
    if shareable_url(origin) {
        Ok(())
    } else {
        Err(DeviceError::InvalidOrigin)
    }
}

fn shareable_url(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("https://") {
        return match rest.split(['/', '?', '#']).next() {
            Some(host) => !host.is_empty(),
            None => false,
        };
    }
    let Some(rest) = value.strip_prefix("http://localhost") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#') {
        return true;
    }
    let Some(after_colon) = rest.strip_prefix(':') else {
        return false;
    };
    match after_colon.split(['/', '?', '#']).next() {
        Some(port) => !port.is_empty() && port.chars().all(|character| character.is_ascii_digit()),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{DeviceBroker, DeviceError, DeviceKind, GeoFix, PermissionState, ShareData};

    const ORIGIN: &str = "https://shop.test";

    #[test]
    fn device_data_stays_hidden_until_the_embedder_grants() -> Result<(), DeviceError> {
        let mut broker = DeviceBroker::new();
        broker.set_clipboard("secret");
        broker.set_geolocation(GeoFix {
            latitude: -33.8,
            longitude: 151.2,
            accuracy: 12.0,
        })?;
        assert_eq!(
            broker.permission(ORIGIN, DeviceKind::Geolocation)?,
            PermissionState::Prompt
        );
        assert_eq!(
            broker.current_position(ORIGIN),
            Err(DeviceError::NotAllowed)
        );
        assert_eq!(broker.read_clipboard(ORIGIN), Err(DeviceError::NotAllowed));
        assert_eq!(
            broker.write_clipboard(ORIGIN, "changed"),
            Err(DeviceError::NotAllowed)
        );
        assert_eq!(
            broker.request_wake_lock(ORIGIN),
            Err(DeviceError::NotAllowed)
        );
        broker.grant(ORIGIN, DeviceKind::Geolocation)?;
        let fix = broker.current_position(ORIGIN)?;
        assert_eq!(fix.latitude, -33.8);
        assert_eq!(fix.longitude, 151.2);
        broker.deny(ORIGIN, DeviceKind::Geolocation)?;
        assert_eq!(
            broker.current_position(ORIGIN),
            Err(DeviceError::NotAllowed)
        );
        broker.grant(ORIGIN, DeviceKind::ClipboardRead)?;
        assert_eq!(broker.read_clipboard(ORIGIN)?, "secret");
        broker.grant(ORIGIN, DeviceKind::ClipboardWrite)?;
        broker.write_clipboard(ORIGIN, "public")?;
        assert_eq!(broker.read_clipboard(ORIGIN)?, "public");
        broker.grant(ORIGIN, DeviceKind::WakeLock)?;
        let id = broker.request_wake_lock(ORIGIN)?;
        assert!(broker.wake_lock_held(ORIGIN));
        broker.release_wake_lock(ORIGIN);
        assert!(!broker.wake_lock_held(ORIGIN));
        assert_ne!(broker.request_wake_lock(ORIGIN)?, id);
        broker.grant(ORIGIN, DeviceKind::Badging)?;
        broker.set_badge(ORIGIN, Some(4))?;
        assert_eq!(broker.badge(ORIGIN), Some(4));
        broker.set_badge(ORIGIN, None)?;
        assert_eq!(broker.badge(ORIGIN), None);
        broker.grant(ORIGIN, DeviceKind::Share)?;
        let data = ShareData {
            title: Some("Shop".to_owned()),
            text: None,
            url: Some("https://shop.test/item".to_owned()),
        };
        assert_eq!(
            broker.share(ORIGIN, data.clone(), false),
            Err(DeviceError::NotAllowed)
        );
        broker.share(ORIGIN, data, true)?;
        assert_eq!(broker.shares_for(ORIGIN).len(), 1);
        assert!(broker.grant("http://shop.test", DeviceKind::Share).is_err());
        Ok(())
    }
}
