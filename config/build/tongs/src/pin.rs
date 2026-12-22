//! Gamepad PIN verification (spec Sections 8.4 and 12).
//!
//! The PIN is a convenience unlock for the lock screen only. It
//! never substitutes for the account password anywhere else (sudo,
//! polkit and Duo flows keep the real credential path). Rules from
//! the spec:
//!   - 6 digits minimum.
//!   - Rate limited with exponential backoff.
//!   - After 10 failed attempts, PIN unlock latches off until a
//!     successful PASSWORD unlock resets it.
//! Storage: a salted SHA-256 verifier file, 0600, never plaintext,
//! never in the image, never synced. The hashing here is a verifier
//! for a rate-limited local unlock, not a password KDF; the spec's
//! threat model is casual access, and the latch plus backoff is the
//! actual control.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MIN_PIN_LEN: usize = 6;
pub const MAX_ATTEMPTS: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct PinVerifier {
    salt: [u8; 16],
    hash: [u8; 32],
}

fn hash_pin(salt: &[u8; 16], pin: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(pin.as_bytes());
    h.finalize().into()
}

impl PinVerifier {
    pub fn new(pin: &str, salt: [u8; 16]) -> anyhow::Result<Self> {
        validate_pin(pin)?;
        Ok(PinVerifier {
            salt,
            hash: hash_pin(&salt, pin),
        })
    }

    pub fn verify(&self, pin: &str) -> bool {
        // Constant-shape compare: always hash, compare all bytes.
        let candidate = hash_pin(&self.salt, pin);
        let mut diff = 0u8;
        for i in 0..32 {
            diff |= candidate[i] ^ self.hash[i];
        }
        diff == 0
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut buf = Vec::with_capacity(48);
        buf.extend_from_slice(&self.salt);
        buf.extend_from_slice(&self.hash);
        std::fs::write(path, buf)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let buf = std::fs::read(path)?;
        if buf.len() != 48 {
            anyhow::bail!("pin verifier file has wrong length");
        }
        let mut salt = [0u8; 16];
        let mut hash = [0u8; 32];
        salt.copy_from_slice(&buf[..16]);
        hash.copy_from_slice(&buf[16..]);
        Ok(PinVerifier { salt, hash })
    }
}

pub fn validate_pin(pin: &str) -> anyhow::Result<()> {
    if pin.len() < MIN_PIN_LEN {
        anyhow::bail!("PIN must be at least {MIN_PIN_LEN} digits");
    }
    if !pin.chars().all(|c| c.is_ascii_digit()) {
        anyhow::bail!("PIN must be digits only");
    }
    Ok(())
}

/// Rate-limit state, persisted next to the verifier so a daemon
/// restart does not reset the backoff or the latch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AttemptState {
    pub failures: u32,
    /// Unix seconds until which attempts are refused.
    pub locked_until: u64,
    /// Latched off after MAX_ATTEMPTS failures until a password
    /// unlock clears it.
    pub pin_disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttemptOutcome {
    Ok,
    WrongPin { attempts_left: u32 },
    Backoff { retry_after: Duration },
    PinDisabled,
}

impl AttemptState {
    pub fn backoff_for(failures: u32) -> Duration {
        // 0 failures: no backoff. Then 2s, 4s, 8s ... capped at 300s.
        if failures == 0 {
            return Duration::ZERO;
        }
        let secs = 2u64.saturating_pow(failures.min(9)).min(300);
        Duration::from_secs(secs)
    }

    pub fn attempt(
        &mut self,
        verifier: &PinVerifier,
        pin: &str,
        now: SystemTime,
    ) -> AttemptOutcome {
        let now_s = now.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if self.pin_disabled {
            return AttemptOutcome::PinDisabled;
        }
        if now_s < self.locked_until {
            return AttemptOutcome::Backoff {
                retry_after: Duration::from_secs(self.locked_until - now_s),
            };
        }
        if verifier.verify(pin) {
            self.failures = 0;
            self.locked_until = 0;
            AttemptOutcome::Ok
        } else {
            self.failures += 1;
            if self.failures >= MAX_ATTEMPTS {
                self.pin_disabled = true;
                return AttemptOutcome::PinDisabled;
            }
            let backoff = Self::backoff_for(self.failures);
            self.locked_until = now_s + backoff.as_secs();
            AttemptOutcome::WrongPin {
                attempts_left: MAX_ATTEMPTS - self.failures,
            }
        }
    }

    /// A successful password unlock clears failures, backoff and the
    /// latch (spec 12 item 2).
    pub fn reset_after_password_unlock(&mut self) {
        self.failures = 0;
        self.locked_until = 0;
        self.pin_disabled = false;
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = format!(
            "failures={}\nlocked_until={}\npin_disabled={}\n",
            self.failures, self.locked_until, self.pin_disabled
        );
        std::fs::write(path, text)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Self {
        let mut st = AttemptState::default();
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let mut it = line.splitn(2, '=');
                match (it.next(), it.next()) {
                    (Some("failures"), Some(v)) => st.failures = v.parse().unwrap_or(0),
                    (Some("locked_until"), Some(v)) => st.locked_until = v.parse().unwrap_or(0),
                    (Some("pin_disabled"), Some(v)) => st.pin_disabled = v == "true",
                    _ => {}
                }
            }
        }
        st
    }
}

pub fn default_verifier_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home).join(".local/state/tongs/pin.verifier")
}

pub fn default_state_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home).join(".local/state/tongs/pin.state")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verifier() -> PinVerifier {
        PinVerifier::new("123456", [7u8; 16]).unwrap()
    }

    #[test]
    fn verify_accepts_and_rejects() {
        let v = verifier();
        assert!(v.verify("123456"));
        assert!(!v.verify("123457"));
        assert!(!v.verify("12345"));
    }

    #[test]
    fn pin_validation_rules() {
        assert!(validate_pin("12345").is_err());
        assert!(validate_pin("12345a").is_err());
        assert!(validate_pin("123456").is_ok());
        assert!(validate_pin("987654321").is_ok());
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("pin.verifier");
        verifier().save(&p).unwrap();
        let loaded = PinVerifier::load(&p).unwrap();
        assert!(loaded.verify("123456"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(AttemptState::backoff_for(0), Duration::ZERO);
        assert_eq!(AttemptState::backoff_for(1), Duration::from_secs(2));
        assert_eq!(AttemptState::backoff_for(3), Duration::from_secs(8));
        assert_eq!(AttemptState::backoff_for(20), Duration::from_secs(300));
    }

    #[test]
    fn ten_failures_latch_pin_off_until_password_reset() {
        let v = verifier();
        let mut st = AttemptState::default();
        let mut now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        for _ in 0..9 {
            // Jump past each backoff window.
            now += Duration::from_secs(400);
            assert!(matches!(
                st.attempt(&v, "000000", now),
                AttemptOutcome::WrongPin { .. }
            ));
        }
        now += Duration::from_secs(400);
        assert_eq!(st.attempt(&v, "000000", now), AttemptOutcome::PinDisabled);
        // Even the correct PIN is refused while latched.
        assert_eq!(st.attempt(&v, "123456", now), AttemptOutcome::PinDisabled);
        st.reset_after_password_unlock();
        assert_eq!(st.attempt(&v, "123456", now), AttemptOutcome::Ok);
    }

    #[test]
    fn backoff_blocks_attempts_inside_window() {
        let v = verifier();
        let mut st = AttemptState::default();
        let now = UNIX_EPOCH + Duration::from_secs(500_000);
        assert!(matches!(
            st.attempt(&v, "000000", now),
            AttemptOutcome::WrongPin { .. }
        ));
        assert!(matches!(
            st.attempt(&v, "123456", now + Duration::from_secs(1)),
            AttemptOutcome::Backoff { .. }
        ));
    }
}
