//! Which registry entry points a client believes.
//!
//! `registry.json` is the only document of a hosted registry that changes and
//! that nothing else identifies, so it is signed with Ed25519. Everything below
//! it is named by a SHA-256 digest. See `docs/adr/0002-registry-trust.md`.
use std::time::{SystemTime, UNIX_EPOCH};

use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use super::snapshot::{REGISTRY_ROOT_SCHEMA, RegistryRoot};
use crate::PqtyError;

/// Schema of a signed registry entry point.
pub const REGISTRY_SIGNED_SCHEMA: &str = "pqty.registry-signed/v1";

/// Where the registry of this project is published.
pub(crate) const DEFAULT_REGISTRY: &str = "https://backmatter.github.io/registry";

/// Keys that may sign [`DEFAULT_REGISTRY`] and its mirrors. The first signs in
/// the publishing workflow; the second is kept offline to replace it.
pub(crate) const DEFAULT_KEYS: [&str; 2] = [
    "ed25519:a7e5b413d286b8e685ed89fd68b55c0290c96bfca93213d004d18da24a6ac0da",
    "ed25519:3acdc6b4ba95904b0c90ad3de030fd88a1fe9f5ace52cc89bd6607fa1310ff23",
];

/// How long a signature is valid. The registry is signed again every week, so
/// this is how many missed weeks its users do not notice.
const VALIDITY_SECONDS: u64 = 60 * 24 * 60 * 60;
/// Clocks may differ by this much before a signature counts as premature.
const CLOCK_TOLERANCE_SECONDS: u64 = 24 * 60 * 60;

const KEY_PREFIX: &str = "ed25519:";
/// Separates these signatures from any other use of the same key.
const CONTEXT: &str = "pqty registry root v1\n";

/// An Ed25519 public key, written `ed25519:<64 hex digits>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublicKey(Vec<u8>);

impl PublicKey {
    pub(crate) fn parse(text: &str) -> Result<Self, PqtyError> {
        text.strip_prefix(KEY_PREFIX)
            .and_then(|digits| hex::decode(digits).ok())
            .filter(|bytes| bytes.len() == 32)
            .map(Self)
            .ok_or_else(|| {
                invalid(format!(
                    "invalid registry key {text}; expected ed25519:<64 hex digits>"
                ))
            })
    }

    /// The keys built into pqty.
    pub(crate) fn defaults() -> Result<Vec<Self>, PqtyError> {
        DEFAULT_KEYS.iter().map(|key| Self::parse(key)).collect()
    }
}

impl std::fmt::Display for PublicKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{KEY_PREFIX}{}", hex::encode(&self.0))
    }
}

/// The secret half of a registry key. It has no `Debug` output on purpose.
pub(crate) struct SigningKey(Ed25519KeyPair);

impl SigningKey {
    /// A new key and the text that stores it.
    pub(crate) fn generate() -> Result<(Self, String), PqtyError> {
        let seed = ring::rand::generate::<[u8; 32]>(&ring::rand::SystemRandom::new())
            .map_err(|_| invalid("the system has no secure random numbers"))?
            .expose();
        let text = hex::encode(seed);
        Ok((Self::parse(&text)?, text))
    }

    /// Read a key written by [`Self::generate`]. Errors never quote it.
    pub(crate) fn parse(text: &str) -> Result<Self, PqtyError> {
        hex::decode(text.trim())
            .ok()
            .and_then(|seed| Ed25519KeyPair::from_seed_unchecked(&seed).ok())
            .map(Self)
            .ok_or_else(|| invalid("the registry signing key is malformed"))
    }

    pub(crate) fn public(&self) -> PublicKey {
        PublicKey(self.0.public_key().as_ref().to_vec())
    }
}

/// A registry entry point and the signatures over its exact text.
#[derive(Debug, Serialize, Deserialize)]
struct SignedRoot {
    schema: String,
    /// The [`RegistryRoot`] document as text, so that nobody has to agree on a
    /// canonical form of JSON.
    signed: String,
    signatures: Vec<RootSignature>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RootSignature {
    key: String,
    signature: String,
}

#[derive(Deserialize)]
struct Header {
    schema: String,
}

fn message(text: &str) -> Vec<u8> {
    [CONTEXT.as_bytes(), text.as_bytes()].concat()
}

/// Sign `root` for the next [`VALIDITY_SECONDS`].
pub(crate) fn sign_root(
    mut root: RegistryRoot,
    keys: &[SigningKey],
    now: u64,
) -> Result<Vec<u8>, PqtyError> {
    root.signed_at = Some(now);
    root.expires_at = Some(now + VALIDITY_SECONDS);
    let signed = serde_json::to_string(&root)?;
    let signatures = keys
        .iter()
        .map(|key| RootSignature {
            key: key.public().to_string(),
            signature: hex::encode(key.0.sign(&message(&signed))),
        })
        .collect();
    let mut bytes = serde_json::to_vec_pretty(&SignedRoot {
        schema: REGISTRY_SIGNED_SCHEMA.to_string(),
        signed,
        signatures,
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Read an entry point from the user's own disk, signed or not.
pub(crate) fn read_local_root(bytes: &[u8]) -> Result<RegistryRoot, PqtyError> {
    let header: Header = serde_json::from_slice(bytes)?;
    let root: RegistryRoot = if header.schema == REGISTRY_SIGNED_SCHEMA {
        serde_json::from_str(&serde_json::from_slice::<SignedRoot>(bytes)?.signed)?
    } else {
        serde_json::from_slice(bytes)?
    };
    root.validate()?;
    Ok(root)
}

/// Read an entry point from a host, which one of `keys` must have signed.
/// Whether it is current is a separate question; see [`check_current`].
pub(crate) fn read_signed_root(
    bytes: &[u8],
    keys: &[PublicKey],
    location: &str,
) -> Result<RegistryRoot, PqtyError> {
    let header: Header = serde_json::from_slice(bytes)
        .map_err(|_| invalid(format!("{location} did not answer with a registry index")))?;
    if header.schema == REGISTRY_ROOT_SCHEMA {
        return Err(invalid(format!(
            "the registry index of {location} is not signed; refusing to use it"
        )));
    }
    if header.schema != REGISTRY_SIGNED_SCHEMA {
        return Err(invalid(format!(
            "unsupported registry document {}; update pqty",
            header.schema
        )));
    }
    let document: SignedRoot = serde_json::from_slice(bytes)?;
    let message = message(&document.signed);
    let genuine = document.signatures.iter().any(|entry| {
        let Ok(signature) = hex::decode(&entry.signature) else {
            return false;
        };
        keys.iter()
            .filter(|key| key.to_string() == entry.key)
            .any(|key| {
                UnparsedPublicKey::new(&ED25519, &key.0)
                    .verify(&message, &signature)
                    .is_ok()
            })
    });
    if !genuine {
        return Err(invalid(format!(
            "the registry index of {location} has no valid signature from a trusted key; refusing to use it (another registry needs --registry-key)"
        )));
    }
    let root: RegistryRoot = serde_json::from_str(&document.signed)?;
    root.validate()?;
    if root.signed_at.is_none() || root.expires_at.is_none() {
        return Err(invalid(format!(
            "the registry index of {location} does not say how long it is valid"
        )));
    }
    Ok(root)
}

/// Refuse an index that expired, so that a host cannot hide newer ones forever.
pub(crate) fn check_current(
    root: &RegistryRoot,
    location: &str,
    now: u64,
) -> Result<(), PqtyError> {
    if root.expires_at.is_some_and(|expires| expires <= now) {
        return Err(invalid(format!(
            "the registry index of {location} is outdated: it expired {} day(s) ago. Refusing to choose packages from it; locked projects still install. Check this computer's clock, or work from the cache with --offline",
            (now - root.expires_at.unwrap_or(now)).div_ceil(24 * 60 * 60)
        )));
    }
    if root
        .signed_at
        .is_some_and(|signed| signed > now + CLOCK_TOLERANCE_SECONDS)
    {
        return Err(invalid(format!(
            "the registry index of {location} was signed in the future; check this computer's clock"
        )));
    }
    Ok(())
}

/// Seconds since 1970.
pub(crate) fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn invalid(message: impl Into<String>) -> PqtyError {
    PqtyError::Usage(message.into())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::registry::snapshot::{DocumentReference, SnapshotReference};

    fn root() -> RegistryRoot {
        let reference = DocumentReference {
            digest: format!("sha256:{}", "a".repeat(64)),
            size: 1,
        };
        RegistryRoot {
            schema: REGISTRY_ROOT_SCHEMA.into(),
            id: "pqty".into(),
            requires: Vec::new(),
            signed_at: None,
            expires_at: None,
            latest: "2026-07-26".into(),
            snapshots: BTreeMap::from([(
                "2026-07-26".into(),
                SnapshotReference {
                    digest: reference.digest.clone(),
                    size: 1,
                    community: reference,
                },
            )]),
        }
    }

    #[test]
    fn built_in_keys_are_two_different_keys() {
        let keys = PublicKey::defaults().unwrap();
        assert_ne!(keys[0], keys[1]);
        assert!(keys.iter().all(|key| key.0 != vec![0; 32]));
        assert!(PublicKey::parse("ed25519:00").is_err());
        assert!(PublicKey::parse(&"0".repeat(64)).is_err());
    }

    #[test]
    fn only_a_trusted_key_over_the_exact_text_is_accepted() {
        let (signer, stored) = SigningKey::generate().unwrap();
        let (stranger, _) = SigningKey::generate().unwrap();
        assert_eq!(
            SigningKey::parse(&format!("{stored}\n")).unwrap().public(),
            signer.public()
        );
        let keys = [signer.public()];
        let read = |bytes: &[u8]| {
            read_signed_root(bytes, &keys, "example").map_err(|error| error.to_string())
        };
        let bytes = sign_root(root(), std::slice::from_ref(&signer), 1000).unwrap();
        let accepted = read(&bytes).unwrap();
        assert_eq!(accepted.signed_at, Some(1000));
        assert_eq!(read_local_root(&bytes).unwrap(), accepted);

        // A second signature allows a change of keys.
        let (next, _) = SigningKey::generate().unwrap();
        read(&sign_root(root(), &[next, signer], 1000).unwrap()).unwrap();

        let foreign = sign_root(root(), std::slice::from_ref(&stranger), 1000).unwrap();
        assert!(read(&foreign).unwrap_err().contains("no valid signature"));
        // Claiming the trusted key does not help.
        let forged = String::from_utf8(foreign)
            .unwrap()
            .replace(&stranger.public().to_string(), &keys[0].to_string());
        assert!(
            read(forged.as_bytes())
                .unwrap_err()
                .contains("no valid signature")
        );
        let text = String::from_utf8(bytes).unwrap();
        let tampered = text.replace("2026-07-26", "2026-07-27");
        assert_ne!(tampered, text);
        assert!(
            read(tampered.as_bytes())
                .unwrap_err()
                .contains("no valid signature")
        );
        let unsigned = serde_json::to_vec(&root()).unwrap();
        assert!(read(&unsigned).unwrap_err().contains("is not signed"));
        read_local_root(&unsigned).unwrap();
        assert!(read(b"<html>").unwrap_err().contains("did not answer"));
    }

    #[test]
    fn an_index_is_current_only_for_a_while() {
        let (signer, _) = SigningKey::generate().unwrap();
        let bytes = sign_root(root(), std::slice::from_ref(&signer), 1_000_000).unwrap();
        let root = read_signed_root(&bytes, &[signer.public()], "example").unwrap();
        let check = |now| check_current(&root, "example", now).map_err(|error| error.to_string());
        check(1_000_000).unwrap();
        check(1_000_000 - CLOCK_TOLERANCE_SECONDS).unwrap();
        check(1_000_000 + VALIDITY_SECONDS - 1).unwrap();
        let error = check(1_000_000 + VALIDITY_SECONDS).unwrap_err();
        assert!(error.contains("outdated"), "{error}");
        assert!(check(1).unwrap_err().contains("in the future"));
    }
}
