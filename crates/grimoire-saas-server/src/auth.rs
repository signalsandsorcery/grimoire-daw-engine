//! Clerk-aligned authentication boundary (`IdentityVerifier`) with a local loopback dev provider.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Verified user identity extracted from request headers/cookies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedIdentity {
    /// External subject ID (Clerk-shaped `user_...`).
    pub user_id: String,
    /// Primary email address.
    pub email: String,
    /// Human-readable display name.
    pub display_name: String,
}

/// Request authentication provider (swappable between `LocalDevAuthProvider` and Clerk JWKS).
pub trait IdentityVerifier: Send + Sync {
    /// Verifies the request headers and returns a [`VerifiedIdentity`] if authenticated.
    fn verify_request(&self, headers: &BTreeMap<String, String>) -> Option<VerifiedIdentity>;

    /// Whether it believes whoever asks, without a proof. Such a server listens on this computer only, unless it is
    /// told otherwise, and only such a server has the route that changes the persona.
    fn is_development(&self) -> bool {
        false
    }
}

/// The persona of a request that names none.
pub const DEFAULT_PERSONA: &str = "user_local_dev";

/// The environment variable that names another persona than [`DEFAULT_PERSONA`], for example the owner of projects
/// that an earlier version made.
pub const PERSONA_VAR: &str = "GRIMOIRE_DEV_USER_ID";

/// Local development persona verifier for `127.0.0.1`.
#[derive(Clone, Debug)]
pub struct LocalDevAuthProvider {
    /// Optional fallback persona when neither `x-dev-user-id` nor `sas_dev_user` cookie is present.
    pub default_persona: Option<String>,
}

impl Default for LocalDevAuthProvider {
    fn default() -> Self {
        Self {
            default_persona: Some(DEFAULT_PERSONA.to_owned()),
        }
    }
}

impl LocalDevAuthProvider {
    /// The provider whose default persona is `id`, the value of [`PERSONA_VAR`]; [`DEFAULT_PERSONA`] if there is none.
    /// An id that is not a persona is refused: a server that answered every request with 401 would not say why.
    pub fn with_default(id: Option<&str>) -> Result<Self, String> {
        let Some(id) = id else {
            return Ok(Self::default());
        };
        let persona = Self::persona_identity(id).ok_or_else(|| {
            format!(
                "{PERSONA_VAR}={id:?} is not a persona: user_local_ and then letters, digits, _ or -, 64 characters at most"
            )
        })?;
        Ok(Self {
            default_persona: Some(persona.user_id),
        })
    }

    /// Validates and constructs a [`VerifiedIdentity`] for a `user_local_*` persona ID.
    pub fn persona_identity(id: &str) -> Option<VerifiedIdentity> {
        let trimmed = id.trim();
        if !trimmed.starts_with("user_local_") || trimmed.len() > 64 {
            return None;
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return None;
        }
        let (email, display_name) = match trimmed {
            DEFAULT_PERSONA => ("dev@local.sas".to_owned(), "Developer (Local)".to_owned()),
            "user_local_guest" => ("guest@local.sas".to_owned(), "Guest (Local)".to_owned()),
            other => (format!("{other}@local.sas"), other.to_owned()),
        };
        Some(VerifiedIdentity {
            user_id: trimmed.to_owned(),
            email,
            display_name,
        })
    }
}

impl IdentityVerifier for LocalDevAuthProvider {
    fn is_development(&self) -> bool {
        true
    }

    fn verify_request(&self, headers: &BTreeMap<String, String>) -> Option<VerifiedIdentity> {
        if let Some(id) = headers.get("x-dev-user-id") {
            return Self::persona_identity(id);
        }
        if let Some(cookie_hdr) = headers.get("cookie") {
            for part in cookie_hdr.split(';') {
                let kv = part.trim();
                if let Some(val) = kv.strip_prefix("sas_dev_user=") {
                    return Self::persona_identity(val);
                }
            }
        }
        self.default_persona
            .as_deref()
            .and_then(Self::persona_identity)
    }
}
