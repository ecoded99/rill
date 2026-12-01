//! Types shared by the Rill host and rendezvous server.

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use p256::ecdsa::{
    Signature, SigningKey, VerifyingKey,
    signature::{Signer, Verifier},
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use url::Url;

pub const PORT: u16 = 47850;
pub const MAX_CALL: usize = 96 * 1024;

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(encoded: &str) -> Result<Vec<u8>> {
    Ok(URL_SAFE_NO_PAD.decode(encoded)?)
}

pub fn token() -> String {
    let mut data = [0u8; 24];
    OsRng.fill_bytes(&mut data);
    b64(data)
}

pub fn fingerprint(bytes: &[u8]) -> String {
    b64(Sha256::digest(bytes))
}

pub fn host_id(public_key: &str) -> Result<String> {
    let bytes = unb64(public_key)?;
    require_public_key(&bytes)?;
    Ok(fingerprint(&bytes))
}

fn require_public_key(bytes: &[u8]) -> Result<VerifyingKey> {
    ensure!(
        bytes.len() == 65 && bytes[0] == 4,
        "invalid P-256 public key"
    );
    VerifyingKey::from_sec1_bytes(bytes).context("invalid public key")
}

pub fn public_key(key: &SigningKey) -> String {
    b64(key.verifying_key().to_encoded_point(false).as_bytes())
}

pub fn encode(value: impl Serialize) -> Result<String> {
    Ok(b64(serde_json::to_vec(&value)?))
}

pub fn decode<T: DeserializeOwned>(value: &str) -> Result<T> {
    Ok(serde_json::from_slice(&unb64(value)?)?)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    View,
    Control,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    Tailscale,
    Kamatera,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Route {
    pub kind: RouteKind,
    pub base: String,
}

pub fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            a == 100 && (64..128).contains(&b)
        }
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

impl Route {
    pub fn validate(&self) -> Result<Url> {
        let url = Url::parse(&self.base)?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "enter the server origin, without a path or credentials"
        );
        match self.kind {
            RouteKind::Kamatera => ensure!(url.scheme() == "https", "Kamatera requires HTTPS"),
            RouteKind::Tailscale => {
                let ip: IpAddr = url
                    .host_str()
                    .context("missing Tailscale address")?
                    .trim_matches(['[', ']'])
                    .parse()
                    .context("use the host's Tailscale IP")?;
                ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && (is_tailnet(ip) || ip.is_loopback()),
                    "the direct listener expects a Tailscale or loopback IP"
                );
            }
        }
        Ok(url)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Invitation {
    pub v: u8,
    pub host: String,
    pub host_key: String,
    pub label: String,
    pub routes: Vec<Route>,
    pub code: String,
    pub role: Role,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Device {
    pub id: String,
    pub label: String,
    pub public_key: String,
    pub role: Role,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Call {
    pub action: String,
    pub nonce: String,
    pub public_key: String,
    pub data: String,
    pub proof: String,
}

impl Call {
    pub fn signing_bytes(&self, host: &str) -> Vec<u8> {
        format!(
            "rill/1/request\n{host}\n{}\n{}\n{}\n{}",
            self.action, self.nonce, self.public_key, self.data
        )
        .into_bytes()
    }

    pub fn verify_signature(&self, host: &str) -> Result<()> {
        let key = require_public_key(&unb64(&self.public_key)?)?;
        let signature = Signature::from_slice(&unb64(&self.proof)?)?;
        key.verify(&self.signing_bytes(host), &signature)
            .context("device signature rejected")
    }

    pub fn verify_invite(&self, host: &str, key: &[u8]) -> Result<()> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key)?;
        mac.update(&self.signing_bytes(host));
        mac.verify_slice(&unb64(&self.proof)?)
            .context("pairing code rejected")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Reply {
    pub data: String,
    pub proof: String,
}

impl Reply {
    pub fn signed(
        key: &SigningKey,
        host: &str,
        call: &Call,
        value: impl Serialize,
    ) -> Result<Self> {
        let data = encode(value)?;
        let message = format!(
            "rill/1/reply\n{host}\n{}\n{}\n{data}",
            call.action, call.nonce
        );
        let signature: Signature = key.sign(message.as_bytes());
        Ok(Self {
            data,
            proof: b64(signature.to_bytes()),
        })
    }
}

#[derive(Deserialize, Serialize)]
pub struct RelayRequest {
    pub request_id: String,
    pub call: Call,
}

#[derive(Deserialize, Serialize)]
pub struct RelayResponse {
    pub request_id: String,
    pub status: u16,
    pub body: serde_json::Value,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    Video,
    Patches,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Profile {
    Patches,
    Economy,
    Balanced,
    Full,
}

impl Profile {
    pub fn settings(self, role: Role) -> (u32, u32, u32) {
        if role == Role::View {
            return match self {
                Self::Patches => (480, 3, 110_000),
                Self::Economy => (640, 15, 240_000),
                Self::Balanced => (854, 24, 650_000),
                Self::Full => (1080, 30, 1_600_000),
            };
        }
        match self {
            Self::Patches => (480, 3, 110_000),
            Self::Economy => (640, 7, 325_000),
            Self::Balanced => (960, 16, 1_200_000),
            Self::Full => (1920, 30, 5_500_000),
        }
    }

    fn from_bitrate(bps: u32) -> Self {
        match bps {
            2_100_000.. => Self::Full,
            570_000.. => Self::Balanced,
            185_000.. => Self::Economy,
            _ => Self::Patches,
        }
    }
}

pub struct AdaptiveProfile {
    pub current: Profile,
    good_samples: u8,
    upgrade: Option<Profile>,
    pub patch_bandwidth: u32,
}

impl Default for AdaptiveProfile {
    fn default() -> Self {
        Self {
            current: Profile::Patches,
            good_samples: 0,
            upgrade: None,
            patch_bandwidth: 75_000,
        }
    }
}

impl AdaptiveProfile {
    pub fn start(&mut self, bps: u32, loss_percent: f64, rtt_ms: u32) {
        *self = Self::default();
        let (target, constrained) = self.target(bps, loss_percent, rtt_ms, 0);
        if !constrained {
            self.current = target;
        }
    }

    fn target(&mut self, bps: u32, loss_percent: f64, delay_ms: u32, queue_bytes: usize) -> (Profile, bool) {
        let constrained = loss_percent >= 8.0 || delay_ms >= 900 || queue_bytes > 10_000;
        let effective_bitrate = if constrained {
            bps.saturating_mul(50) / 100
        } else {
            bps
        };
        self.patch_bandwidth = (effective_bitrate * 7 / 10).clamp(8_000, 128_000);
        let target = Profile::from_bitrate(effective_bitrate);
        // A steady high-quality stream should survive small variations in the
        // bandwidth probe near the upgrade threshold.
        let target = if self.current == Profile::Full && !constrained && effective_bitrate >= 1_750_000 {
            Profile::Full
        } else {
            target
        };
        (target, constrained)
    }

    /// Apply fresh congestion feedback between the periodic upgrade samples.
    pub fn back_off(&mut self, bps: u32, loss_percent: f64, delay_ms: u32, queue_bytes: usize) {
        let (target, constrained) = self.target(bps, loss_percent, delay_ms, queue_bytes);
        if target <= self.current || constrained {
            self.current = self.current.min(target);
            self.good_samples = 0;
            self.upgrade = None;
        }
    }

    /// Require four consistent periodic samples to raise quality during a session.
    pub fn update(&mut self, bps: u32, loss_percent: f64, delay_ms: u32, queue_bytes: usize) {
        let (target, constrained) = self.target(bps, loss_percent, delay_ms, queue_bytes);
        if target < self.current {
            self.current = target;
            self.good_samples = 0;
            self.upgrade = None;
        } else if target > self.current && !constrained {
            let supported = self.upgrade.map_or(target, |previous| previous.min(target));
            self.upgrade = Some(supported);
            self.good_samples += 1;
            if self.good_samples >= 4 {
                self.current = supported;
                self.good_samples = 0;
                self.upgrade = None;
            }
        } else {
            self.good_samples = 0;
            self.upgrade = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_uses_capacity_but_recovery_requires_sustained_feedback() {
        let mut profile = AdaptiveProfile::default();
        profile.start(128_000, 0.0, 0);
        assert_eq!(profile.current, Profile::Patches);
        profile.start(5_000_000, 8.0, 300);
        assert_eq!(profile.current, Profile::Patches);
        profile.start(5_000_000, 0.0, 20);
        assert_eq!(profile.current, Profile::Full);
        profile.back_off(32_000, 0.0, 300, 0);
        assert_eq!(profile.current, Profile::Patches);
        assert_eq!(profile.patch_bandwidth, 22_400);
        for _ in 0..8 {
            profile.back_off(1_000_000, 0.0, 20, 0);
        }
        assert_eq!(profile.current, Profile::Patches);
        for _ in 0..4 {
            profile.update(1_000_000, 0.0, 20, 0);
        }
        assert_eq!(profile.current, Profile::Balanced);
    }

    #[test]
    fn full_video_ignores_small_bandwidth_dips_and_still_backs_off() {
        let mut profile = AdaptiveProfile::default();
        profile.start(2_400_000, 0.0, 30);
        for bitrate in [2_020_000, 2_120_000, 1_800_000, 2_200_000] {
            profile.back_off(bitrate, 0.0, 30, 0);
            profile.update(bitrate, 0.0, 30, 0);
            assert_eq!(profile.current, Profile::Full);
        }
        profile.back_off(1_800_000, 10.0, 300, 0);
        assert_eq!(profile.current, Profile::Balanced);
        profile.back_off(128_000, 0.0, 300, 0);
        assert_eq!(profile.current, Profile::Patches);
    }

    #[test]
    fn recovering_link_can_upgrade_while_capacity_rises() {
        let mut profile = AdaptiveProfile::default();
        for rate in [350_000, 800_000, 700_000] {
            profile.update(rate, 0.0, 30, 0);
        }
        assert_eq!(profile.current, Profile::Patches);
        profile.update(900_000, 0.0, 30, 0);
        assert_eq!(profile.current, Profile::Economy);
        for _ in 0..4 {
            profile.update(900_000, 0.0, 30, 0);
        }
        assert_eq!(profile.current, Profile::Balanced);
    }

    #[test]
    fn weak_link_drops_fast_and_recovers_after_four_samples() {
        let mut profile = AdaptiveProfile::default();
        profile.update(128_000, 2.0, 300, 0);
        assert_eq!(profile.current, Profile::Patches);
        for _ in 0..3 {
            profile.update(800_000, 0.0, 60, 0);
        }
        assert_eq!(profile.current, Profile::Patches);
        profile.update(800_000, 0.0, 60, 0);
        assert_eq!(profile.current, Profile::Balanced);
        profile.update(800_000, 10.0, 300, 0);
        assert_eq!(profile.current, Profile::Economy);
    }

    #[test]
    fn route_restrictions() {
        let direct = |base: &str| {
            Route {
                kind: RouteKind::Tailscale,
                base: base.into(),
            }
            .validate()
        };
        assert!(direct("http://100.80.0.2:47850").is_ok());
        assert!(direct("http://100.128.0.2:47850").is_err());
        assert!(direct("http://127.0.0.1:47850/v1").is_err());
    }
}
