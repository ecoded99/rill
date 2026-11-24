use anyhow::{Context, Result, ensure};
use p256::ecdsa::SigningKey;
use rand_core_workaround::new_key;
use rill_protocol::{
    Call, Device, Invitation, Reply, Role, Route, decode, encode, fingerprint, host_id, public_key,
    token, unb64,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod rand_core_workaround {
    use p256::{ecdsa::SigningKey, elliptic_curve::rand_core::OsRng};
    pub fn new_key() -> SigningKey {
        SigningKey::random(&mut OsRng)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct SavedDevices {
    devices: Vec<Device>,
}

struct PendingInvite {
    expires: Instant,
    role: Role,
    secret: Vec<u8>,
}

#[derive(Deserialize)]
struct PairRequest {
    invite_id: String,
    label: String,
}

pub struct Access {
    key: SigningKey,
    pub host_key: String,
    pub id: String,
    devices: SavedDevices,
    file: PathBuf,
    invites: HashMap<String, PendingInvite>,
    challenges: HashMap<String, (String, Instant)>,
}

pub(crate) fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let staging = path.with_extension(format!("{}.tmp", token()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result.context("could not save paired devices")
}

impl Access {
    pub fn load(directory: &Path) -> Result<Self> {
        fs::create_dir_all(directory)?;
        let key_file = directory.join("identity.key");
        let key = match fs::read(&key_file) {
            Ok(bytes) => SigningKey::from_slice(&bytes).context("invalid host identity")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                use std::io::Write;
                let key = new_key();
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&key_file)
                {
                    Ok(mut file) => {
                        file.write_all(key.to_bytes().as_ref())?;
                        file.sync_all()?;
                        key
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        SigningKey::from_slice(&fs::read(&key_file)?)?
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        };
        let file = directory.join("devices.json");
        let devices = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid paired device store")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => SavedDevices::default(),
            Err(error) => return Err(error.into()),
        };
        let host_key = public_key(&key);
        let id = host_id(&host_key)?;
        Ok(Self {
            key,
            host_key,
            id,
            devices,
            file,
            invites: HashMap::new(),
            challenges: HashMap::new(),
        })
    }

    pub fn devices(&self) -> Vec<Device> {
        self.devices.devices.clone()
    }

    pub fn invite(&mut self, role: Role, label: String, routes: Vec<Route>) -> Result<String> {
        self.invites
            .retain(|_, pending| pending.expires > Instant::now());
        ensure!(self.invites.len() < 16, "too many outstanding invitations");
        let code = token();
        let secret = unb64(&code)?;
        self.invites.insert(
            fingerprint(&secret),
            PendingInvite {
                expires: Instant::now() + Duration::from_secs(300),
                role,
                secret,
            },
        );
        Ok(format!(
            "rill1.{}",
            encode(Invitation {
                v: 1,
                host: self.id.clone(),
                host_key: self.host_key.clone(),
                label,
                routes,
                code,
                role,
            })?
        ))
    }

    pub fn challenge(&mut self, call: &Call) -> Result<Reply> {
        host_id(&call.public_key)?;
        ensure!(unb64(&call.nonce)?.len() == 24, "invalid viewer nonce");
        self.challenges
            .retain(|_, (_, expires)| *expires > Instant::now());
        ensure!(self.challenges.len() < 1024, "too many pending requests");
        let challenge = token();
        self.challenges.insert(
            challenge.clone(),
            (
                call.public_key.clone(),
                Instant::now() + Duration::from_secs(45),
            ),
        );
        self.reply(call, json!({ "challenge": challenge }))
    }

    fn check_nonce(&mut self, call: &Call) -> Result<()> {
        let pending = self
            .challenges
            .get(&call.nonce)
            .context("challenge expired or used")?;
        ensure!(
            pending.0 == call.public_key && pending.1 > Instant::now(),
            "challenge expired"
        );
        self.challenges.remove(&call.nonce);
        Ok(())
    }

    pub fn pair(&mut self, call: &Call) -> Result<Reply> {
        let request: PairRequest = decode(&call.data)?;
        let pending = self
            .invites
            .get(&request.invite_id)
            .context("pairing code expired or used")?;
        ensure!(pending.expires > Instant::now(), "pairing code expired");
        call.verify_invite(&self.id, &pending.secret)?;
        let label = request.label.trim();
        ensure!(
            !label.is_empty()
                && label.chars().count() <= 48
                && !label.chars().any(char::is_control),
            "enter a device name of up to 48 characters"
        );
        let device = Device {
            id: host_id(&call.public_key)?,
            label: label.to_owned(),
            public_key: call.public_key.clone(),
            role: pending.role,
        };
        ensure!(self.devices.devices.len() < 64, "device limit reached");
        ensure!(
            !self
                .devices
                .devices
                .iter()
                .any(|entry| entry.id == device.id),
            "this key is already paired"
        );
        self.check_nonce(call)?;
        let mut devices = self.devices();
        devices.push(device.clone());
        self.save(devices)?;
        self.invites.remove(&request.invite_id);
        self.reply(call, device)
    }

    pub fn authenticate(&mut self, call: &Call) -> Result<Device> {
        let device = self
            .devices
            .devices
            .iter()
            .find(|device| device.public_key == call.public_key)
            .context("device is not paired")?
            .clone();
        call.verify_signature(&self.id)?;
        self.check_nonce(call)?;
        Ok(device)
    }

    pub fn revoke(&mut self, id: &str) -> Result<()> {
        let mut devices = self.devices();
        devices.retain(|device| device.id != id);
        self.save(devices)
    }

    fn save(&mut self, devices: Vec<Device>) -> Result<()> {
        let next = SavedDevices { devices };
        replace(&self.file, &serde_json::to_vec(&next)?)?;
        self.devices = next;
        Ok(())
    }

    pub fn reply(&self, call: &Call, data: impl Serialize) -> Result<Reply> {
        Reply::signed(&self.key, &self.id, call, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};
    use p256::ecdsa::{Signature, signature::Signer};
    use rill_protocol::b64;
    use sha2::Sha256;

    #[test]
    fn a_view_invite_binds_one_key_and_revoke_invalidates_it() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("rill-auth-{}", token()));
        let result = verify_access(&directory);
        for file in ["devices.json", "identity.key"] {
            let _ = fs::remove_file(directory.join(file));
        }
        let _ = fs::remove_dir(directory);
        result
    }

    fn verify_access(directory: &Path) -> Result<()> {
        let mut host = Access::load(directory)?;
        let key = new_key();
        let invitation = host.invite(Role::View, "Test host".into(), vec![])?;
        let invitation: Invitation = decode(invitation.strip_prefix("rill1.").unwrap())?;
        let secret = unb64(&invitation.code)?;
        let mut call = Call {
            public_key: public_key(&key),
            nonce: token(),
            action: "challenge".into(),
            data: String::new(),
            proof: String::new(),
        };
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "pair".into();
        call.data = encode(json!({"label":"Android","invite_id":fingerprint(&secret)}))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)?;
        mac.update(&call.signing_bytes(&host.id));
        call.proof = b64(mac.finalize().into_bytes());
        let grant: Device = decode(&host.pair(&call)?.data)?;
        assert_eq!(grant.role, Role::View);
        assert!(host.pair(&call).is_err());

        let mut host = Access::load(directory)?;
        assert_eq!(host.devices().len(), 1);
        assert_eq!(host.devices()[0].id, grant.id);
        call.action = "challenge".into();
        call.nonce = token();
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "device".into();
        call.data = encode(json!({}))?;
        let signed: Signature = key.sign(&call.signing_bytes(&host.id));
        call.proof = b64(signed.to_bytes());
        assert_eq!(host.authenticate(&call)?.role, Role::View);
        assert!(host.authenticate(&call).is_err());

        let control = host.invite(Role::Control, "Test host".into(), vec![])?;
        let control: Invitation = decode(control.strip_prefix("rill1.").unwrap())?;
        let secret = unb64(&control.code)?;
        call.action = "challenge".into();
        call.nonce = token();
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "pair".into();
        call.data = encode(json!({"label":"Android","invite_id":fingerprint(&secret)}))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)?;
        mac.update(&call.signing_bytes(&host.id));
        call.proof = b64(mac.finalize().into_bytes());
        assert!(host.pair(&call).is_err());
        assert_eq!(host.devices()[0].role, Role::View);

        let invite_id = fingerprint(&secret);
        let unused_key = new_key();
        call.public_key = public_key(&unused_key);
        call.action = "challenge".into();
        call.nonce = token();
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "pair".into();
        call.data = encode(json!({"label":"Android","invite_id":invite_id}))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)?;
        mac.update(&call.signing_bytes(&host.id));
        call.proof = b64(mac.finalize().into_bytes());
        let original_expiry = host.invites[&invite_id].expires;
        host.invites.get_mut(&invite_id).unwrap().expires = Instant::now();
        assert_eq!(host.pair(&call).unwrap_err().to_string(), "pairing code expired");
        assert_eq!(host.devices().len(), 1);
        host.invites.get_mut(&invite_id).unwrap().expires = original_expiry;
        let reply = host.pair(&call)?;
        let approved: Device = decode(&reply.data)?;
        let signed_message = format!("rill/1/reply\n{}\n{}\n{}\n{}", host.id, call.action, call.nonce, reply.data);
        let signature = Signature::from_slice(&unb64(&reply.proof)?)?;
        use p256::ecdsa::signature::Verifier;
        host.key.verifying_key().verify(signed_message.as_bytes(), &signature)?;
        assert_eq!(approved.role, Role::Control);
        call.public_key = public_key(&new_key());
        call.action = "challenge".into();
        call.nonce = token();
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "pair".into();
        let mut mac = Hmac::<Sha256>::new_from_slice(&secret)?;
        mac.update(&call.signing_bytes(&host.id));
        call.proof = b64(mac.finalize().into_bytes());
        assert_eq!(host.pair(&call).unwrap_err().to_string(), "pairing code expired or used");
        host.revoke(&approved.id)?;

        call.public_key = public_key(&key);
        call.action = "challenge".into();
        call.nonce = token();
        let challenge: serde_json::Value = decode(&host.challenge(&call)?.data)?;
        call.nonce = challenge["challenge"].as_str().unwrap().into();
        call.action = "device".into();
        call.data = encode(json!({}))?;
        let signed: Signature = key.sign(&call.signing_bytes(&host.id));
        call.proof = b64(signed.to_bytes());
        host.revoke(&grant.id)?;
        assert!(Access::load(directory)?.devices().is_empty());
        assert!(host.authenticate(&call).is_err());
        Ok(())
    }
}
