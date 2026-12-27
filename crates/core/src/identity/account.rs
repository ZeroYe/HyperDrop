//! Cross-platform Xiaomi Lyra identity, pure-Rust P-256 device certificates, and multi-account store.
use super::http::{account_post, required};
use crate::{
    Result,
    common::{ensure_private_dir_sync, epoch_secs, save_private, write_private_file_sync},
};
use anyhow::{Context, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use der::{
    Any, Decode, DecodePem, Encode, EncodePem, Tag, Tagged,
    asn1::{BitString, SetOfVec, Utf8StringRef},
    oid::ObjectIdentifier,
    pem::LineEnding,
};
use ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{DerSignature, SigningKey, VerifyingKey};
use pkcs8::{DecodePrivateKey, EncodePrivateKey};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spki::{AlgorithmIdentifierOwned, DecodePublicKey, EncodePublicKey, SubjectPublicKeyInfoOwned};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use x509_cert::{
    Certificate,
    attr::AttributeTypeAndValue,
    name::{RdnSequence, RelativeDistinguishedName},
    request::{CertReq, CertReqInfo, Version as CsrVersion},
};

const OID_CN: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
const OID_ECDSA_WITH_SHA256: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");

fn is_valid_install_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

fn create_or_read_install_id(root: &Path, id_file: &Path) -> Result<String> {
    ensure_private_dir_sync(root)?;
    let fresh = uuid::Uuid::new_v4().simple().to_string();
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(id_file)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(fresh.as_bytes())
                .context("failed to write install-id")?;
            let _ = file.sync_all();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(id_file, std::fs::Permissions::from_mode(0o600));
            }
            Ok(fresh)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = std::fs::read_to_string(id_file)
                .context("failed to re-read existing install-id after race")?;
            ensure!(
                is_valid_install_id(&existing),
                "existing install-id is corrupt after concurrent creation"
            );
            Ok(existing.trim().to_owned())
        }
        Err(err) => Err(err).context("failed to create install-id"),
    }
}

/// Derive a stable per-`(install, uid, profile)` device ID so logging out and
/// signing back into the same Xiaomi account on the same PC never registers a
/// duplicate PC entry on the phone, while keeping different accounts unlinkable.
fn stable_device_id(
    root: &Path,
    prefix: &str,
    uid: &str,
    profile: DeviceProfile,
) -> Result<String> {
    let id_file = root.join("install-id");
    let install_id = match std::fs::read_to_string(&id_file) {
        Ok(s) if is_valid_install_id(&s) => s.trim().to_owned(),
        Ok(_) => {
            let ts = epoch_secs();
            let mut backup = root.join(format!("install-id.corrupt.{ts}"));
            let mut suffix = 1u32;
            while backup.exists() && suffix <= 100 {
                backup = root.join(format!("install-id.corrupt.{ts}.{suffix}"));
                suffix += 1;
            }
            if backup.exists() {
                backup = root.join(format!("install-id.corrupt.{ts}.{}", uuid::Uuid::new_v4()));
            }
            tracing::warn!(
                "corrupt install-id at {}; backing up to {} and regenerating",
                id_file.display(),
                backup.display()
            );
            std::fs::rename(&id_file, &backup).context("failed to back up corrupt install-id")?;
            create_or_read_install_id(root, &id_file)?
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            create_or_read_install_id(root, &id_file)?
        }
        Err(err) => return Err(err).context("failed to read install-id"),
    };
    let mut hasher = Sha256::new();
    hasher.update(install_id.as_bytes());
    hasher.update(b":");
    hasher.update(uid.trim().as_bytes());
    hasher.update(b":");
    hasher.update(profile.slug().as_bytes());
    let digest = hex::encode(hasher.finalize());
    Ok(format!("{prefix}-{}", &digest[..32]))
}

fn device_subject(uid: &str, device_id: &str, device_type: u32) -> String {
    let device = URL_SAFE_NO_PAD.encode(Sha256::digest(device_id.as_bytes()));
    let account = URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{device}{uid}").as_bytes()));
    format!("lyra.{account}.{device}.{device_type}")
}

fn validate_dates(cert: &Certificate) -> Result<()> {
    let now = SystemTime::now();
    let nb = cert.tbs_certificate.validity.not_before.to_system_time();
    let na = cert.tbs_certificate.validity.not_after.to_system_time();
    ensure!(
        now >= nb && now <= na,
        "account certificate is expired or not yet valid"
    );
    Ok(())
}

pub(crate) fn extract_common_name(cert: &Certificate) -> Result<String> {
    for rdn in &cert.tbs_certificate.subject.0 {
        for atv in rdn.0.iter() {
            if atv.oid == OID_CN {
                let tag = atv.value.tag();
                if matches!(
                    tag,
                    Tag::Utf8String | Tag::PrintableString | Tag::Ia5String | Tag::TeletexString
                ) {
                    return Ok(std::str::from_utf8(atv.value.value())?.to_owned());
                }
                return Ok(String::from_utf8_lossy(atv.value.value()).into_owned());
            }
        }
    }
    anyhow::bail!("certificate missing CN")
}

pub(crate) fn extract_verifying_key(cert: &Certificate) -> Result<VerifyingKey> {
    let spki_der = cert.tbs_certificate.subject_public_key_info.to_der()?;
    VerifyingKey::from_public_key_der(&spki_der)
        .map_err(|e| anyhow::anyhow!("invalid peer P-256 public key in cert: {e}"))
}

pub(crate) fn verify_cert_signature(cert: &Certificate, issuer_key: &VerifyingKey) -> Result<()> {
    let tbs_der = cert.tbs_certificate.to_der()?;
    let sig_bytes = cert
        .signature
        .as_bytes()
        .context("certificate signature not byte-aligned")?;
    let sig = DerSignature::from_bytes(sig_bytes)
        .map_err(|e| anyhow::anyhow!("invalid DER ECDSA signature in cert: {e}"))?;
    issuer_key
        .verify(&tbs_der, &sig)
        .map_err(|e| anyhow::anyhow!("certificate signature verification failed: {e}"))?;
    Ok(())
}

pub(crate) fn build_csr_pem(cn: &str, signing_key: &SigningKey) -> Result<String> {
    // Xiaomi's native CN exceeds X.520's 64-character PrintableString limit, so use UTF8String.
    let cn_val = Any::from(Utf8StringRef::new(cn)?);
    let atv = AttributeTypeAndValue {
        oid: OID_CN,
        value: cn_val,
    };
    let mut rdn_set = SetOfVec::new();
    rdn_set.insert(atv)?;
    let subject = RdnSequence(vec![RelativeDistinguishedName(rdn_set)]);

    let verifying_key = signing_key.verifying_key();
    let spki_doc = verifying_key
        .to_public_key_der()
        .map_err(|e| anyhow::anyhow!("encode SPKI failed: {e}"))?;
    let spki = SubjectPublicKeyInfoOwned::from_der(spki_doc.as_bytes())?;

    let info = CertReqInfo {
        version: CsrVersion::V1,
        subject,
        public_key: spki,
        attributes: Default::default(),
    };
    let info_der = info.to_der()?;
    let sig: DerSignature = signing_key.sign(&info_der);
    let csr = CertReq {
        info,
        algorithm: AlgorithmIdentifierOwned {
            oid: OID_ECDSA_WITH_SHA256,
            parameters: None,
        },
        signature: BitString::from_bytes(&sig.to_bytes())?,
    };
    Ok(csr.to_pem(LineEnding::LF)?)
}

/// Supported local PC identity profiles (`PC(4)` and `OTHER_PC(21)` coexist equally).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceProfile {
    #[default]
    Pc,
    OtherPc,
}

impl DeviceProfile {
    pub fn device_type(self) -> u32 {
        match self {
            Self::Pc => Account::PC_DEVICE_TYPE,
            Self::OtherPc => Account::OTHER_PC_DEVICE_TYPE,
        }
    }

    pub fn from_device_type(device_type: u32) -> Option<Self> {
        match device_type {
            Account::PC_DEVICE_TYPE => Some(Self::Pc),
            Account::OTHER_PC_DEVICE_TYPE => Some(Self::OtherPc),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Pc => "pc",
            Self::OtherPc => "other-pc",
        }
    }

    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pc" | "4" => Some(Self::Pc),
            "other_pc" | "other-pc" | "21" => Some(Self::OtherPc),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pc => "PC (4)",
            Self::OtherPc => "OTHER_PC (21)",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceRegion {
    #[default]
    Cn,
    Sg,
    De,
    Ru,
    I2,
    Us,
}

impl ServiceRegion {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Cn => "cn",
            Self::Sg => "sg",
            Self::De => "de",
            Self::Ru => "ru",
            Self::I2 => "i2",
            Self::Us => "us",
        }
    }

    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "cn" => Some(Self::Cn),
            "sg" | "global" => Some(Self::Sg),
            "de" | "eu" => Some(Self::De),
            "ru" => Some(Self::Ru),
            "i2" | "in" => Some(Self::I2),
            "us" => Some(Self::Us),
            _ => None,
        }
    }

    pub fn idm_origin(self) -> &'static str {
        match self {
            Self::Cn => "https://idm.api.io.mi.com",
            Self::Sg => "https://sg-idm.api.io.mi.com",
            Self::De => "https://de-idm.api.io.mi.com",
            Self::Ru => "https://ru-idm.api.io.mi.com",
            Self::I2 => "https://i2-idm.api.io.mi.com",
            Self::Us => "https://us-idm.api.io.mi.com",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub sid: String,
    pub user_id: String,
    pub c_user_id: String,
    pub security: String,
    pub service_token: String,
    #[serde(default)]
    pub region: ServiceRegion,
}

impl Credentials {
    pub async fn load(directory: impl AsRef<Path>) -> Result<Self> {
        let bytes = tokio::fs::read(directory.as_ref().join("credentials.json"))
            .await
            .context("read account credentials")?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn cookie(&self) -> String {
        format!(
            "serviceToken={}; cUserId={}",
            self.service_token, self.c_user_id
        )
    }
}

#[derive(Clone)]
pub struct Account {
    pub directory: PathBuf,
    pub uid: String,
    pub device_id: String,
    pub device_type: u32,
    pub region: ServiceRegion,
    pub pkey: SigningKey,
    pub cert2: Certificate,
    pub cert3: Certificate,
}

impl Account {
    pub const PC_DEVICE_TYPE: u32 = 4;
    pub const OTHER_PC_DEVICE_TYPE: u32 = 21;

    pub fn profile(&self) -> DeviceProfile {
        DeviceProfile::from_device_type(self.device_type).unwrap_or(DeviceProfile::Pc)
    }

    pub fn account_key(&self) -> String {
        format!("{}-{}", self.uid, self.profile().slug())
    }

    pub async fn load_profile(
        directory: impl AsRef<Path>,
        expected: DeviceProfile,
    ) -> Result<Self> {
        let account = Self::load(directory).await?;
        ensure!(
            account.profile() == expected,
            "profile in directory is {}, expected {}",
            account.profile().label(),
            expected.label()
        );
        Ok(account)
    }

    pub async fn load(directory: impl AsRef<Path>) -> Result<Self> {
        let directory = directory.as_ref().to_path_buf();
        let credentials = Credentials::load(&directory).await?;
        ensure!(
            credentials.sid == "miconnect",
            "device certificate requires a miconnect account directory"
        );
        let device: serde_json::Value =
            serde_json::from_slice(&tokio::fs::read(directory.join("device.json")).await?)?;
        let device_id = required(&device, "device_id")?.to_string();
        let device_type = device["device_type"]
            .as_u64()
            .context("missing device_type")? as u32;
        ensure!(
            matches!(
                device_type,
                Self::PC_DEVICE_TYPE | Self::OTHER_PC_DEVICE_TYPE
            ),
            "local profile must be PC (4) or OTHER_PC (21)"
        );
        let key_pem = tokio::fs::read_to_string(directory.join("device-key.pem")).await?;
        let pkey = SigningKey::from_pkcs8_pem(&key_pem)
            .map_err(|e| anyhow::anyhow!("failed to parse PKCS#8 device private key: {e}"))?;
        let cert2 = Certificate::from_pem(&tokio::fs::read(directory.join("cert2.pem")).await?)?;
        let cert3 = Certificate::from_pem(&tokio::fs::read(directory.join("cert3.pem")).await?)?;
        let account = Self {
            directory,
            uid: credentials.user_id,
            device_id,
            device_type,
            region: credentials.region,
            pkey,
            cert2,
            cert3,
        };
        account.validate()?;
        Ok(account)
    }

    pub fn short_id(&self) -> String {
        hex::encode_upper(Sha256::digest(self.device_id.as_bytes()))[..8].to_string()
    }

    pub fn full_id(&self) -> String {
        hex::encode_upper(Sha256::digest(self.device_id.as_bytes()))
    }

    pub fn account_id(&self) -> String {
        hex::encode_upper(Sha256::digest(self.uid.as_bytes()))
    }

    pub(crate) fn validate_peer_certificate(
        &self,
        cert: &Certificate,
        peer_type: u32,
        expected_short: Option<&str>,
    ) -> Result<String> {
        validate_dates(cert)?;
        let account_public = extract_verifying_key(&self.cert2)?;
        verify_cert_signature(cert, &account_public)
            .context("invalid peer certificate account signature")?;
        let cn = extract_common_name(cert)?;
        let parts: Vec<_> = cn.split('.').collect();
        ensure!(
            (parts.len() == 4 || parts.len() == 5)
                && parts[0] == "lyra"
                && parts[3].parse::<u32>()? == peer_type,
            "peer certificate device type mismatch"
        );
        ensure!(
            parts[1]
                == URL_SAFE_NO_PAD.encode(Sha256::digest(
                    format!("{}{}", parts[2], self.uid).as_bytes()
                )),
            "peer does not belong to the same Xiaomi account"
        );
        ensure!(
            parts.len() != 5 || parts[4].parse::<u32>()? & 1 == 0,
            "peer requested unsupported IoT certificate branch"
        );
        let short = hex::encode_upper(URL_SAFE_NO_PAD.decode(parts[2])?);
        ensure!(short.len() >= 8, "certificate device hash is too short");
        let short = short[..8].to_owned();
        if let Some(expected) = expected_short {
            ensure!(
                expected == short,
                "peer certificate does not match Physical identity"
            );
        }
        Ok(short)
    }

    fn peer_certificate_path(&self, peer_short: &str, peer_type: u32) -> Result<PathBuf> {
        ensure!(
            peer_short.len() == 8 && peer_short.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid cached phone certificate identity"
        );
        Ok(self
            .directory
            .join("peer-certificates")
            .join(format!("{peer_short}-{peer_type}.pem")))
    }

    pub(crate) fn cache_peer_certificate(
        &self,
        cert: &Certificate,
        peer_short: &str,
        peer_type: u32,
    ) -> Result<()> {
        let path = self.peer_certificate_path(peer_short, peer_type)?;
        let pem = cert.to_pem(LineEnding::LF)?;
        write_private_file_sync(&path, pem.as_bytes())
            .context("save verified phone certificate cache")
    }

    pub(crate) fn load_peer_public_key(
        &self,
        peer_short: &str,
        peer_type: u32,
    ) -> Result<Option<VerifyingKey>> {
        let path = self.peer_certificate_path(peer_short, peer_type)?;
        let pem = match std::fs::read(path) {
            Ok(pem) => pem,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read phone certificate cache"),
        };
        let cert = Certificate::from_pem(&pem).context("parse phone certificate cache")?;
        self.validate_peer_certificate(&cert, peer_type, Some(peer_short))
            .context("cached phone certificate verification failed")?;
        Ok(Some(extract_verifying_key(&cert)?))
    }

    fn validate(&self) -> Result<()> {
        validate_dates(&self.cert2)?;
        validate_dates(&self.cert3)?;
        let name = extract_common_name(&self.cert3)?;
        ensure!(
            name == device_subject(&self.uid, &self.device_id, self.device_type),
            "device certificate does not match local identity"
        );
        let cert_pub = extract_verifying_key(&self.cert3)?;
        ensure!(
            &cert_pub == self.pkey.verifying_key(),
            "device certificate does not match local private key"
        );
        let account_public = extract_verifying_key(&self.cert2)?;
        verify_cert_signature(&self.cert3, &account_public)
            .context("invalid device certificate account signature")?;
        Ok(())
    }

    pub async fn register_profile(
        directory: impl AsRef<Path>,
        profile: DeviceProfile,
    ) -> Result<Self> {
        let directory = directory.as_ref();
        let credentials = Credentials::load(directory).await?;
        ensure!(
            credentials.sid == "miconnect",
            "device registration requires miconnect credentials"
        );
        let device_path = directory.join("device.json");
        if device_path.exists() {
            let existing: serde_json::Value =
                serde_json::from_slice(&tokio::fs::read(&device_path).await?)?;
            let existing_type = existing["device_type"]
                .as_u64()
                .context("missing device_type")? as u32;
            ensure!(
                existing_type == profile.device_type(),
                "directory is already registered as device type {existing_type}"
            );
        }
        let client = Client::new();
        let cert2 = account_post(
            &client,
            &credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert",
            b"{}",
        )
        .await?;
        save_private(
            &directory.join("cert2.pem"),
            required(&cert2, "cert")?.as_bytes(),
        )
        .await?;
        if !device_path.exists() {
            let prefix = if cfg!(windows) {
                "win"
            } else if cfg!(target_os = "macos") {
                "mac"
            } else {
                "linux"
            };
            let root = directory.parent().unwrap_or(directory);
            let stable_id = stable_device_id(root, prefix, &credentials.user_id, profile)?;
            let value = serde_json::json!({
                "device_id": stable_id,
                "device_type": profile.device_type(),
                "created_epoch": epoch_secs()
            });
            save_private(&device_path, &serde_json::to_vec_pretty(&value)?).await?;
        }
        let device: serde_json::Value =
            serde_json::from_slice(&tokio::fs::read(&device_path).await?)?;
        let device_id = required(&device, "device_id")?;
        let device_type = device["device_type"]
            .as_u64()
            .context("missing device_type")? as u32;
        ensure!(
            matches!(
                device_type,
                Self::PC_DEVICE_TYPE | Self::OTHER_PC_DEVICE_TYPE
            ),
            "local profile must be PC (4) or OTHER_PC (21)"
        );
        let key_path = directory.join("device-key.pem");
        let pkey = if key_path.exists() {
            let pem = tokio::fs::read_to_string(&key_path).await?;
            SigningKey::from_pkcs8_pem(&pem)
                .map_err(|e| anyhow::anyhow!("invalid stored private key: {e}"))?
        } else {
            let pkey = SigningKey::random(&mut rand::rngs::OsRng);
            let pem = pkey
                .to_pkcs8_pem(LineEnding::LF)
                .map_err(|e| anyhow::anyhow!("encode private key PEM failed: {e}"))?;
            save_private(&key_path, pem.as_bytes()).await?;
            pkey
        };
        let csr = build_csr_pem(
            &device_subject(&credentials.user_id, device_id, device_type),
            &pkey,
        )?;
        save_private(&directory.join("device.csr.pem"), csr.as_bytes()).await?;
        let payload = serde_json::json!({
            "did": URL_SAFE_NO_PAD.encode(Sha256::digest(device_id.as_bytes())),
            "deviceType": device_type,
            "csr": csr
        });
        let mut json = serde_json::to_vec(&payload)?;
        json.push(b'\n');
        let cert3 = account_post(
            &client,
            &credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert",
            &json,
        )
        .await?;
        save_private(
            &directory.join("cert3.pem"),
            required(&cert3, "cert")?.as_bytes(),
        )
        .await?;
        Self::load_profile(directory, profile).await
    }

    const DM_LYRA_BIZ_CODE: i32 = 1;

    /// URL-safe base64 SHA-256 of `device_id`, matching the `did` sent to `getCert`
    /// and Xiaomi's `dm/lyra/*` cloud device management endpoints.
    pub fn lyra_did(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.device_id.as_bytes()))
    }

    async fn load_miconnect_credentials(&self) -> Result<Credentials> {
        let credentials = Credentials::load(&self.directory).await?;
        ensure!(
            credentials.sid == "miconnect",
            "cloud device API requires miconnect credentials"
        );
        Ok(credentials)
    }

    /// Queries Xiaomi's `dm/lyra/pullDeviceInfo` cloud device list for the current account.
    pub async fn pull_cloud_devices(&self) -> Result<serde_json::Value> {
        self.pull_cloud_devices_with_params(Self::DM_LYRA_BIZ_CODE, 0)
            .await
    }

    pub async fn pull_cloud_devices_with_params(
        &self,
        biz_code: i32,
        pull_type: i32,
    ) -> Result<serde_json::Value> {
        let credentials = self.load_miconnect_credentials().await?;
        let client = Client::new();
        let payload = serde_json::json!({
            "bizCode": biz_code,
            "did": self.lyra_did(),
            "maxNum": 50,
            "pullType": pull_type,
        });
        let mut json = serde_json::to_vec(&payload)?;
        json.push(b'\n');
        account_post(
            &client,
            &credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/dm/lyra/pullDeviceInfo",
            &json,
        )
        .await
    }

    /// Lists all PC (`PC (4)` and `OTHER_PC (21)`) devices registered on the user's Xiaomi
    /// cloud account across standard `dm/lyra/pullDeviceInfo` partitions (`bizCode` 1/0,
    /// `pullType` 0/1), deduplicated by `(did, device_type)`.
    pub async fn list_cloud_pcs(&self) -> Result<Vec<CloudPcDevice>> {
        let current_did = self.lyra_did();
        let mut merged: Vec<CloudPcDevice> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut any_ok = false;
        let mut last_err = None;

        for (biz_code, pull_type) in [(Self::DM_LYRA_BIZ_CODE, 0), (Self::DM_LYRA_BIZ_CODE, 1), (0, 0)]
        {
            match self.pull_cloud_devices_with_params(biz_code, pull_type).await {
                Ok(resp) => {
                    any_ok = true;
                    let found =
                        parse_cloud_pc_devices_with_biz(&resp, &current_did, &self.device_id, biz_code);
                    tracing::info!(
                        "[cloud] pullDeviceInfo(bizCode={biz_code}, pullType={pull_type}) returned {} PC entry(s)",
                        found.len()
                    );
                    for pc in found {
                        if seen.insert((pc.did.clone(), pc.device_type)) {
                            merged.push(pc);
                        }
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        "[cloud] pullDeviceInfo(bizCode={biz_code}, pullType={pull_type}) skipped: {err:#}"
                    );
                    last_err = Some(err);
                }
            }
        }
        if !any_ok {
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("pullDeviceInfo failed")));
        }

        merged.sort_by(|a, b| {
            b.is_current
                .cmp(&a.is_current)
                .then_with(|| a.device_type.cmp(&b.device_type))
                .then_with(|| a.display_name.cmp(&b.display_name))
                .then_with(|| a.did.cmp(&b.did))
        });

        for pc in &merged {
            let did_prefix: String = pc.did.chars().take(8).collect();
            tracing::info!(
                "[cloud] PC entry biz={} did={did_prefix}.. type={} current={} synthetic={} name={:?}",
                pc.biz_code,
                pc.device_type,
                pc.is_current,
                is_synthetic_pc_id(&pc.origin_did) || is_synthetic_pc_id(&pc.did),
                pc.display_name
            );
        }

        Ok(merged)
    }

    /// Unbinds/removes this PC device from Xiaomi's cloud device table (`dm/lyra/deleteDevice`)
    /// so phones stop showing stale `"我的小米笔记本"` icons after logout.
    pub async fn delete_cloud_device(&self) -> Result<serde_json::Value> {
        self.delete_cloud_device_entry_with_biz_code(
            Self::DM_LYRA_BIZ_CODE,
            &self.lyra_did(),
            &self.device_id,
            self.device_type,
        )
        .await
    }

    /// Unbinds a specific cloud PC entry by `biz_code` / `did` / `origin_did` / `device_type`,
    /// falling back to `did` as `originDid` when `origin_did` is empty.
    pub async fn delete_cloud_device_entry_with_biz_code(
        &self,
        biz_code: i32,
        did: &str,
        origin_did: &str,
        device_type: u32,
    ) -> Result<serde_json::Value> {
        async fn send_delete(
            client: &Client,
            credentials: &Credentials,
            biz: i32,
            device_type: u32,
            did: &str,
            origin: &str,
        ) -> Result<serde_json::Value> {
            let payload = serde_json::json!({
                "bizCode": biz,
                "deviceType": device_type,
                "did": did,
                "originDid": origin,
            });
            let mut json = serde_json::to_vec(&payload)?;
            json.push(b'\n');
            account_post(
                client,
                credentials,
                "/appgateway/miot/miconnect_server/MiconnectService/dm/lyra/deleteDevice",
                &json,
            )
            .await
        }

        let credentials = self.load_miconnect_credentials().await?;
        let client = Client::new();
        let first_origin = origin_did.trim();
        match send_delete(&client, &credentials, biz_code, device_type, did, first_origin).await {
            Ok(v) => Ok(v),
            Err(first_err) => {
                if first_origin.is_empty()
                    && let Ok(v) = send_delete(&client, &credentials, biz_code, device_type, did, did).await
                {
                    return Ok(v);
                }
                let alt_biz = if biz_code == Self::DM_LYRA_BIZ_CODE {
                    0
                } else {
                    Self::DM_LYRA_BIZ_CODE
                };
                let alt_origin = if first_origin.is_empty() {
                    did
                } else {
                    first_origin
                };
                if let Ok(v) =
                    send_delete(&client, &credentials, alt_biz, device_type, did, alt_origin).await
                {
                    return Ok(v);
                }
                Err(first_err)
            }
        }
    }

    /// Encodes the `ext.net_service` protobuf payload matching Xiaomi `dmsdk` /
    /// `TrustedDeviceInfoFrame` wire fields so `dm/lyra/updateDevice` updates the
    /// custom display name shown in HyperOS phone share sheets.
    pub fn build_cloud_device_info_json(&self, device_name: &str) -> Result<String> {
        encode_cloud_device_info_json(
            &self.device_id,
            self.device_type,
            self.region,
            &self.full_id(),
            &self.short_id(),
            device_name,
        )
    }

    /// Uploads the custom PC device name to Xiaomi's cloud `dm/lyra/updateDevice`
    /// endpoint with `pushPolicy = 1` so phones refresh the share-sheet label.
    pub async fn sync_cloud_device_name(&self, device_name: &str) -> Result<serde_json::Value> {
        let device_info_json = self.build_cloud_device_info_json(device_name)?;
        self.update_cloud_device(&device_info_json, 1).await
    }

    /// Uploads updated cloud device metadata (`dm/lyra/updateDevice`) for this PC.
    pub async fn update_cloud_device(
        &self,
        device_info_json: &str,
        push_policy: i32,
    ) -> Result<serde_json::Value> {
        let credentials = self.load_miconnect_credentials().await?;
        let client = Client::new();
        let did = self.lyra_did();
        let payload = serde_json::json!({
            "bizCode": Self::DM_LYRA_BIZ_CODE,
            "deviceType": self.device_type,
            "did": did,
            "originDid": self.device_id,
            "deviceInfo": device_info_json,
            "pushPolicy": push_policy,
            "msgPushType": 0,
            "uniDid": did,
        });
        let mut json = serde_json::to_vec(&payload)?;
        json.push(b'\n');
        account_post(
            &client,
            &credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/dm/lyra/updateDevice",
            &json,
        )
        .await
    }

    /// Inspects Xiaomi Cloud `dm/lyra/pullDeviceInfo` for stale duplicate PC entries
    /// (older synthetic `win-`/`linux-`/`mac-`/`pc_` IDs or unnamed `"我的小米笔记本"`
    /// ghosts other than the active device), deletes them via `dm/lyra/deleteDevice`,
    /// pushes this PC's real `device_name` via `dm/lyra/updateDevice`, and returns the
    /// refreshed cloud PC list.
    pub async fn cleanup_duplicate_cloud_pcs(
        &self,
        device_name: &str,
    ) -> Result<CloudDuplicateCleanupReport> {
        let pcs = self.list_cloud_pcs().await?;
        let mut report = CloudDuplicateCleanupReport {
            total_pcs: pcs.len(),
            removed: 0,
            failed: 0,
            kept_other_pcs: 0,
            synced_name: false,
            remaining_pcs: Vec::new(),
        };

        for pc in &pcs {
            if pc.is_current {
                continue;
            }
            let did_prefix: String = pc.did.chars().take(8).collect();
            if pc.is_duplicate_candidate(device_name) {
                match self
                    .delete_cloud_device_entry_with_biz_code(
                        pc.biz_code,
                        &pc.did,
                        &pc.origin_did,
                        pc.device_type,
                    )
                    .await
                {
                    Ok(_) => {
                        report.removed += 1;
                        tracing::info!(
                            "[cloud] deleted duplicate PC entry biz={} did={did_prefix}.. type={}",
                            pc.biz_code,
                            pc.device_type
                        );
                    }
                    Err(err) => {
                        report.failed += 1;
                        tracing::warn!(
                            "[cloud] failed to delete duplicate PC entry did={did_prefix}..: {err:#}"
                        );
                    }
                }
            } else {
                report.kept_other_pcs += 1;
            }
        }

        if let Err(err) = self.sync_cloud_device_name(device_name).await {
            tracing::warn!("[cloud] sync_cloud_device_name after cleanup failed: {err:#}");
        } else {
            report.synced_name = true;
        }

        report.remaining_pcs = self.list_cloud_pcs().await.unwrap_or(pcs);
        Ok(report)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudPcDevice {
    pub did: String,
    pub origin_did: String,
    pub device_type: u32,
    pub display_name: String,
    pub is_current: bool,
    #[serde(default = "default_cloud_biz_code")]
    pub biz_code: i32,
}

fn default_cloud_biz_code() -> i32 {
    Account::DM_LYRA_BIZ_CODE
}

impl CloudPcDevice {
    pub fn is_duplicate_candidate(&self, current_device_name: &str) -> bool {
        if self.is_current {
            return false;
        }
        if is_synthetic_pc_id(&self.origin_did) || is_synthetic_pc_id(&self.did) {
            return true;
        }
        let name = self.display_name.trim();
        let cur_name = current_device_name.trim();
        let is_default_or_same_name = name.is_empty()
            || name == "我的小米笔记本"
            || name.eq_ignore_ascii_case("Windows PC")
            || name.eq_ignore_ascii_case("Desktop")
            || (!cur_name.is_empty() && name.eq_ignore_ascii_case(cur_name));
        self.origin_did.trim().is_empty() && is_default_or_same_name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudDuplicateCleanupReport {
    pub total_pcs: usize,
    pub removed: usize,
    pub failed: usize,
    pub kept_other_pcs: usize,
    pub synced_name: bool,
    pub remaining_pcs: Vec<CloudPcDevice>,
}

fn is_synthetic_pc_id(id: &str) -> bool {
    let s = id.trim();
    s.starts_with("win-")
        || s.starts_with("linux-")
        || s.starts_with("mac-")
        || s.starts_with("pc_")
}

#[derive(Default)]
struct NetServiceMeta {
    name: String,
    device_type: Option<u32>,
    market_name: String,
    uni_did: String,
    real_device_name: String,
}

fn read_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn decode_net_service_pb(raw: &[u8]) -> NetServiceMeta {
    let mut meta = NetServiceMeta::default();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(tag) = read_pb_varint(raw, &mut pos) else {
            break;
        };
        let field = (tag >> 3) as u32;
        let wire = (tag & 0x07) as u8;
        match wire {
            0 => {
                let Some(v) = read_pb_varint(raw, &mut pos) else {
                    break;
                };
                if field == 2 {
                    meta.device_type = u32::try_from(v).ok();
                }
            }
            1 => {
                if pos + 8 > raw.len() {
                    break;
                }
                pos += 8;
            }
            2 => {
                let Some(len) = read_pb_varint(raw, &mut pos).and_then(|n| usize::try_from(n).ok())
                else {
                    break;
                };
                if pos + len > raw.len() {
                    break;
                }
                let slice = &raw[pos..pos + len];
                pos += len;
                if let Ok(text) = std::str::from_utf8(slice) {
                    match field {
                        1 => meta.name = text.to_owned(),
                        20 => meta.market_name = text.to_owned(),
                        32 => meta.uni_did = text.to_owned(),
                        37 => meta.real_device_name = text.to_owned(),
                        _ => {}
                    }
                }
            }
            5 => {
                if pos + 4 > raw.len() {
                    break;
                }
                pos += 4;
            }
            _ => break,
        }
    }
    meta
}

fn collect_cloud_device_objects<'a>(
    val: &'a serde_json::Value,
    out: &mut Vec<&'a serde_json::Map<String, serde_json::Value>>,
) {
    match val {
        serde_json::Value::Array(items) => {
            for item in items {
                if let Some(obj) = item.as_object() {
                    if obj.contains_key("did")
                        || obj.contains_key("uniDid")
                        || obj.contains_key("deviceInfo")
                    {
                        out.push(obj);
                    } else {
                        collect_cloud_device_objects(item, out);
                    }
                }
            }
        }
        serde_json::Value::Object(map) => {
            for key in [
                "deviceInfoList",
                "deviceList",
                "devices",
                "list",
                "data",
                "result",
            ] {
                if let Some(child) = map.get(key) {
                    collect_cloud_device_objects(child, out);
                }
            }
        }
        _ => {}
    }
}

pub fn parse_cloud_pc_devices(
    resp: &serde_json::Value,
    current_did: &str,
    current_device_id: &str,
) -> Vec<CloudPcDevice> {
    parse_cloud_pc_devices_with_biz(resp, current_did, current_device_id, Account::DM_LYRA_BIZ_CODE)
}

pub fn parse_cloud_pc_devices_with_biz(
    resp: &serde_json::Value,
    current_did: &str,
    current_device_id: &str,
    biz_code: i32,
) -> Vec<CloudPcDevice> {
    let mut objs = Vec::new();
    collect_cloud_device_objects(resp, &mut objs);
    let mut seen_dids = std::collections::BTreeSet::new();
    let mut out = Vec::new();

    for obj in objs {
        let mut did = obj
            .get("did")
            .or_else(|| obj.get("uniDid"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let mut origin_did = obj
            .get("originDid")
            .or_else(|| obj.get("origin_did"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let mut device_type = obj
            .get("deviceType")
            .or_else(|| obj.get("device_type"))
            .or_else(|| obj.get("type"))
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok());
        let mut display_name = obj
            .get("deviceName")
            .or_else(|| obj.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();

        // Parse nested `deviceInfo` (stringified JSON or object containing `ext.net_service`).
        let parsed_info: Option<serde_json::Value> = match obj.get("deviceInfo") {
            Some(serde_json::Value::String(s)) => serde_json::from_str(s).ok(),
            Some(v @ serde_json::Value::Object(_)) => Some(v.clone()),
            _ => None,
        };
        if let Some(info) = parsed_info {
            if did.is_empty()
                && let Some(d) = info.get("did").and_then(|v| v.as_str())
            {
                did = d.trim().to_owned();
            }
            if device_type.is_none() {
                device_type = info
                    .get("type")
                    .or_else(|| info.get("deviceType"))
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u32::try_from(n).ok());
            }
            if let Some(b64) = info
                .get("ext")
                .and_then(|e| e.get("net_service"))
                .and_then(|v| v.as_str())
                && let Ok(raw) = STANDARD.decode(b64.trim())
            {
                let meta = decode_net_service_pb(&raw);
                if device_type.is_none() {
                    device_type = meta.device_type;
                }
                if origin_did.is_empty() && !meta.uni_did.is_empty() {
                    origin_did = meta.uni_did;
                }
                if display_name.is_empty() {
                    display_name = if !meta.real_device_name.is_empty() {
                        meta.real_device_name
                    } else if !meta.name.is_empty() {
                        meta.name
                    } else {
                        meta.market_name
                    };
                }
            }
        }

        let Some(dt) = device_type else {
            continue;
        };
        if !matches!(dt, Account::PC_DEVICE_TYPE | Account::OTHER_PC_DEVICE_TYPE) || did.is_empty() {
            continue;
        }
        if !seen_dids.insert(did.clone()) {
            continue;
        }
        let is_current = did == current_did
            || (!origin_did.is_empty() && origin_did == current_device_id);
        out.push(CloudPcDevice {
            did,
            origin_did,
            device_type: dt,
            display_name,
            is_current,
            biz_code,
        });
    }
    out
}

fn encode_cloud_device_info_json(
    device_id: &str,
    device_type: u32,
    region: ServiceRegion,
    full_id: &str,
    short_id: &str,
    device_name: &str,
) -> Result<String> {
    let name = device_name.trim();
    let effective_name = if name.is_empty() { "Windows PC" } else { name };
    let mut pb = Vec::with_capacity(256);
    fn push_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut byte = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        }
    }
    fn push_varint_field(out: &mut Vec<u8>, field: u32, val: u64) {
        push_varint(out, u64::from(field) << 3);
        push_varint(out, val);
    }
    fn push_str_field(out: &mut Vec<u8>, field: u32, s: &str) {
        push_varint(out, ((field as u64) << 3) | 2);
        push_varint(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }

    let region_code = match region {
        ServiceRegion::Cn => "cn",
        ServiceRegion::Sg => "sg",
        ServiceRegion::De => "de",
        ServiceRegion::Ru => "ru",
        ServiceRegion::I2 => "in",
        ServiceRegion::Us => "us",
    };
    let os_code: u64 = if cfg!(windows) {
        3
    } else if cfg!(target_os = "macos") {
        5
    } else {
        4
    };
    let os_version = if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };

    push_str_field(&mut pb, 1, effective_name); // name
    push_varint_field(&mut pb, 2, u64::from(device_type)); // device_type
    push_str_field(&mut pb, 3, full_id); // full_id
    push_varint_field(&mut pb, 10, os_code); // os
    push_str_field(&mut pb, 11, effective_name); // model_name
    push_str_field(&mut pb, 12, "6.0.510.10.1120194"); // lyra_version
    push_varint_field(&mut pb, 16, 1);
    push_varint_field(&mut pb, 18, 0x3FFF); // supported_medium
    push_str_field(&mut pb, 19, region_code); // build_region
    push_str_field(&mut pb, 20, effective_name); // market_name
    push_str_field(&mut pb, 23, short_id); // short_id
    push_str_field(&mut pb, 32, device_id); // uni_did
    push_str_field(&mut pb, 34, os_version); // os_version
    push_str_field(&mut pb, 37, effective_name); // real_device_name / custom_device_name

    let did = URL_SAFE_NO_PAD.encode(Sha256::digest(device_id.as_bytes()));
    let net_service_b64 = STANDARD.encode(&pb);
    let payload = serde_json::json!({
        "did": did,
        "ext": {
            "net_service": net_service_b64,
        },
        "type": device_type,
    });
    let mut s = serde_json::to_string(&payload)?;
    s.push('\n');
    Ok(s)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    pub user_id: String,
    pub profile: DeviceProfile,
    #[serde(default)]
    pub region: ServiceRegion,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub avatar_path: Option<PathBuf>,
}

impl AccountRecord {
    pub fn display_name(&self) -> String {
        if self.label.trim().is_empty() {
            format!("UID {}", self.user_id)
        } else {
            self.label.clone()
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct AccountIndex {
    active_id: Option<String>,
    accounts: Vec<AccountRecord>,
}

#[derive(Clone, Debug)]
pub struct AccountStore {
    root: PathBuf,
}

impl AccountStore {
    pub fn default_store() -> Self {
        Self::new(crate::paths::accounts_dir())
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn account_dir(&self, id: &str) -> Result<PathBuf> {
        validate_account_id(id)?;
        Ok(self.root.join(id))
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn load_index(&self) -> Result<AccountIndex> {
        let path = self.index_path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AccountIndex::default());
            }
            Err(err) => return Err(err).context("failed to read multi-account index"),
        };
        serde_json::from_slice(&bytes).context("failed to parse multi-account index.json")
    }

    fn save_index(&self, index: &AccountIndex) -> Result<()> {
        let json = serde_json::to_vec_pretty(index)?;
        write_private_file_sync(&self.index_path(), &json)
            .context("failed to save multi-account index")
    }

    pub fn list(&self) -> Result<Vec<AccountRecord>> {
        Ok(self.load_index()?.accounts)
    }

    pub fn active_id(&self) -> Result<Option<String>> {
        let index = self.load_index()?;
        if let Some(id) = index.active_id
            && index.accounts.iter().any(|rec| rec.id == id)
        {
            return Ok(Some(id));
        }
        Ok(index.accounts.first().map(|rec| rec.id.clone()))
    }

    pub fn get(&self, id: &str) -> Result<Option<AccountRecord>> {
        Ok(self.load_index()?.accounts.into_iter().find(|r| r.id == id))
    }

    pub fn active_record(&self) -> Result<Option<AccountRecord>> {
        let Some(id) = self.active_id()? else {
            return Ok(None);
        };
        self.get(&id)
    }

    pub fn set_active(&self, id: &str) -> Result<AccountRecord> {
        let mut index = self.load_index()?;
        let record = index
            .accounts
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .with_context(|| format!("account record not found: {id}"))?;
        index.active_id = Some(record.id.clone());
        self.save_index(&index)?;
        Ok(record)
    }

    pub fn update_profile(&self, id: &str, label: String, avatar_path: Option<PathBuf>) -> Result<()> {
        let mut index = self.load_index()?;
        if let Some(rec) = index.accounts.iter_mut().find(|r| r.id == id) {
            if !label.trim().is_empty() {
                rec.label = label.trim().to_owned();
            }
            if avatar_path.is_some() {
                rec.avatar_path = avatar_path;
            }
            self.save_index(&index)?;
        }
        Ok(())
    }

    pub fn new_staging_dir(&self) -> Result<PathBuf> {
        let dir = self
            .root
            .join(".staging")
            .join(uuid::Uuid::new_v4().simple().to_string());
        ensure_private_dir_sync(&dir)?;
        Ok(dir)
    }

    pub async fn commit_credentials(
        &self,
        staging_dir: &Path,
        credentials: &Credentials,
        profile: DeviceProfile,
    ) -> Result<AccountRecord> {
        ensure!(
            !credentials.user_id.trim().is_empty(),
            "account credentials missing user_id"
        );
        let id = format!("{}-{}", credentials.user_id.trim(), profile.slug());
        let target_dir = self.account_dir(&id)?;
        ensure_private_dir_sync(&target_dir)?;
        save_private(
            &target_dir.join("credentials.json"),
            &serde_json::to_vec_pretty(credentials)?,
        )
        .await?;
        let _ = tokio::fs::remove_dir_all(staging_dir).await;

        let mut index = self.load_index()?;
        let record = AccountRecord {
            id: id.clone(),
            user_id: credentials.user_id.trim().to_owned(),
            profile,
            region: credentials.region,
            label: String::new(),
            avatar_path: None,
        };
        if let Some(existing) = index.accounts.iter_mut().find(|r| r.id == id) {
            existing.user_id = record.user_id.clone();
            existing.profile = profile;
            existing.region = credentials.region;
        } else {
            index.accounts.push(record.clone());
        }
        index.active_id = Some(id);
        self.save_index(&index)?;
        Ok(record)
    }

    pub async fn complete_login(
        &self,
        staging_dir: &Path,
        credentials: &Credentials,
        profile: DeviceProfile,
    ) -> Result<(AccountRecord, Account)> {
        let record = self
            .commit_credentials(staging_dir, credentials, profile)
            .await?;
        let dir = self.account_dir(&record.id)?;
        let account = Account::register_profile(&dir, profile).await?;
        Ok((record, account))
    }

    pub async fn load_active(&self) -> Result<Option<(AccountRecord, Account)>> {
        let Some(record) = self.active_record()? else {
            return Ok(None);
        };
        let dir = self.account_dir(&record.id)?;
        let account = Account::load_profile(&dir, record.profile).await?;
        Ok(Some((record, account)))
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let dir = self.account_dir(id)?;
        let mut index = self.load_index()?;
        let before = index.accounts.len();
        index.accounts.retain(|r| r.id != id);
        ensure!(index.accounts.len() < before, "account record not found: {id}");
        if index.active_id.as_deref() == Some(id) {
            index.active_id = index.accounts.first().map(|r| r.id.clone());
        }
        self.save_index(&index)?;
        if dir.exists() {
            std::fs::remove_dir_all(&dir).context("failed to remove account directory")?;
        }
        Ok(())
    }
}

fn validate_account_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id != "."
            && id != ".."
            && !id.starts_with('.')
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid account id: {id}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csr_allows_long_utf8_cn() {
        let key = SigningKey::random(&mut rand::rngs::OsRng);
        let cn = device_subject("1234567890", "win-0123456789abcdef", 4);
        assert!(cn.len() > 64);
        let pem = build_csr_pem(&cn, &key).expect("CSR generation must succeed");
        assert!(pem.starts_with("-----BEGIN CERTIFICATE REQUEST-----"));
    }

    #[test]
    fn device_profile_and_region_roundtrip() {
        assert_eq!(ServiceRegion::default(), ServiceRegion::Cn);
        assert_eq!(ServiceRegion::parse_slug("eu"), Some(ServiceRegion::De));
        assert_eq!(DeviceProfile::Pc.device_type(), 4);
        assert_eq!(DeviceProfile::OtherPc.device_type(), 21);
    }

    #[test]
    fn stable_device_id_is_deterministic_across_relogins_and_distinct_per_account() {
        let root = std::env::temp_dir().join(format!(
            "hyperdrop-stable-did-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let a1 = stable_device_id(&root, "win", "10001", DeviceProfile::Pc).unwrap();
        let a2 = stable_device_id(&root, "win", "10001", DeviceProfile::Pc).unwrap();
        let b1 = stable_device_id(&root, "win", "20002", DeviceProfile::Pc).unwrap();
        let p2 = stable_device_id(&root, "win", "10001", DeviceProfile::OtherPc).unwrap();
        assert_eq!(a1, a2);
        assert_ne!(a1, b1);
        assert_ne!(a1, p2);
        assert!(a1.starts_with("win-"));
        assert_eq!(a1.len(), 36);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cloud_device_info_json_roundtrips_with_net_service_decoder_and_duplicate_parser() {
        let cur_dev = "win-00000000000000000000000000000001";
        let dup_dev = "win-00000000000000000000000000000002";
        let cur_did = URL_SAFE_NO_PAD.encode(Sha256::digest(cur_dev.as_bytes()));
        let dup_did = URL_SAFE_NO_PAD.encode(Sha256::digest(dup_dev.as_bytes()));

        let cur_info = encode_cloud_device_info_json(
            cur_dev,
            Account::PC_DEVICE_TYPE,
            ServiceRegion::Cn,
            "1CC438CE2A67A39A5940E7A987A6B89D35753E26211FE890B26ECD1EF2D0B3AE",
            "1CC438CE",
            "ZeroYe-PC",
        )
        .unwrap();
        let dup_info = encode_cloud_device_info_json(
            dup_dev,
            Account::PC_DEVICE_TYPE,
            ServiceRegion::Cn,
            "2CC438CE2A67A39A5940E7A987A6B89D35753E26211FE890B26ECD1EF2D0B3AE",
            "2CC438CE",
            "我的小米笔记本",
        )
        .unwrap();

        let resp = serde_json::json!({
            "deviceInfoList": [
                { "did": cur_did, "deviceType": 4, "deviceInfo": cur_info },
                { "did": dup_did, "deviceType": 4, "deviceInfo": dup_info },
                { "did": "pc_d624d9998888", "deviceType": 21, "deviceName": "Desktop" },
                { "did": "ghost-no-origin-did", "deviceType": 4, "deviceName": "我的小米笔记本" },
                { "did": "real-xiaomi-laptop", "originDid": "SMBIOS-987654321", "deviceType": 4, "deviceName": "Xiaomi Book Pro 16" },
                { "did": "phone-ignored", "deviceType": 1, "deviceName": "Xiaomi 17 Pro" }
            ]
        });

        let pcs = parse_cloud_pc_devices(&resp, &cur_did, cur_dev);
        assert_eq!(pcs.len(), 5);

        let cur = pcs.iter().find(|p| p.did == cur_did).unwrap();
        assert!(cur.is_current);
        assert_eq!(cur.display_name, "ZeroYe-PC");
        assert_eq!(cur.origin_did, cur_dev);
        assert!(!cur.is_duplicate_candidate("ZeroYe-PC"));

        let dup = pcs.iter().find(|p| p.did == dup_did).unwrap();
        assert!(!dup.is_current);
        assert_eq!(dup.origin_did, dup_dev);
        assert!(dup.is_duplicate_candidate("ZeroYe-PC"));

        let pc_other = pcs.iter().find(|p| p.did == "pc_d624d9998888").unwrap();
        assert_eq!(pc_other.device_type, 21);
        assert!(pc_other.is_duplicate_candidate("ZeroYe-PC"));

        let ghost = pcs.iter().find(|p| p.did == "ghost-no-origin-did").unwrap();
        assert!(ghost.is_duplicate_candidate("ZeroYe-PC"));

        let real_laptop = pcs.iter().find(|p| p.did == "real-xiaomi-laptop").unwrap();
        assert!(!real_laptop.is_duplicate_candidate("ZeroYe-PC"));
    }
}
