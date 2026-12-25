//! One login becomes every key Rustsec needs. The secret itself never leaves the device.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;

/// What gets saved on a device after signing in, instead of the password.
fn derive_account_secret(username: &str, password: &str) -> String {
    let login = format!("rustsec-account-v1:{}:{password}", username.trim().to_lowercase());
    blake3::hash(login.as_bytes()).to_hex().to_string()
}

/// What gets saved for this login, or what is wrong with it.
pub fn sign_in(username: &str, password: &str) -> Result<String, &'static str> {
    let name = username.trim();
    if name.is_empty() {
        return Err("Enter a username.");
    }
    // Anyone can try passwords on their own computer against the public notice board.
    if password.chars().count() < 10 {
        return Err("Use at least 10 characters: whoever guesses this password can use your PC.");
    }
    if password.chars().all(|c| c.is_ascii_digit()) {
        return Err("Numbers alone are easy to guess. Add some words.");
    }
    if password.to_lowercase().contains(&name.to_lowercase()) {
        return Err("The password must not contain the username.");
    }
    Ok(derive_account_secret(name, password))
}

/// Random id a PC picks once. Together with the account it decides that PC's network identity.
pub type DeviceId = [u8; 16];

const NONCE: usize = 12;

#[derive(Clone)]
pub struct Account {
    root: [u8; 32],
}

impl Account {
    /// `secret` is what [`sign_in`] returned.
    ///
    /// Slow on purpose (64 MiB, three passes): public keys made from the login are visible to
    /// anyone, so every password guess against them has to be expensive. Call it once per login.
    pub fn from_secret(secret: &str) -> Self {
        let params = Params::new(64 * 1024, 3, 1, Some(32)).expect("constant parameters are valid");
        let mut root = [0; 32];
        // No server hands out a salt, so it is fixed; the user name is already part of `secret`.
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(secret.as_bytes(), b"rustsec account v2", &mut root)
            .expect("constant sizes are valid");
        Self { root }
    }

    fn derive(&self, purpose: &str, extra: &[u8]) -> [u8; 32] {
        blake3::Hasher::new_derive_key(purpose)
            .update(&self.root)
            .update(extra)
            .finalize()
            .into()
    }

    /// Private key of a PC that shares its screen. Only someone who knows the login can compute it.
    pub fn host_key(&self, device: &DeviceId) -> [u8; 32] {
        self.derive("rustsec v2 host key", device)
    }

    /// Private key that signs the account's list of computers.
    pub fn list_key(&self) -> [u8; 32] {
        self.derive("rustsec v2 computer list", b"")
    }

    /// What a client shows to prove it knows the login. `channel` is unique to one connection,
    /// so an overheard proof is worthless anywhere else. `blake3::Hash` compares in constant time.
    pub fn proof(&self, channel: &[u8; 32]) -> blake3::Hash {
        blake3::keyed_hash(&self.derive("rustsec v2 client proof", b""), channel)
    }

    /// Four digits to compare by eye: no server can tell the user about a typo in the password.
    pub fn code(&self) -> String {
        let bytes = self.derive("rustsec v2 login code", b"");
        format!("{:04}", u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 10_000)
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&self.derive("rustsec v2 sealed text", b"").into())
    }

    /// Hides text (computer names) from the public server that stores the list.
    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let nonce: [u8; NONCE] = rand::random();
        let mut out = nonce.to_vec();
        out.extend(self.cipher().encrypt(&nonce.into(), plain).expect("names are short"));
        out
    }

    pub fn open(&self, sealed: &[u8]) -> Option<Vec<u8>> {
        let (nonce, body) = sealed.split_first_chunk::<NONCE>()?;
        self.cipher().decrypt(nonce.into(), body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(user: &str, password: &str) -> Account {
        Account::from_secret(&derive_account_secret(user, password))
    }

    #[test]
    fn a_login_that_is_easy_to_guess_is_refused() {
        for (user, password) in [("", "long enough 1"), ("ana", "9 letters"), ("ana", "1234567890"), ("ana", "ana ana ana"), ("Budiman", "budiman 123")] {
            assert!(sign_in(user, password).is_err(), "{user} {password}");
        }
        assert_eq!(sign_in(" Ana ", "kopi pahit 7 gelas").unwrap(), sign_in("ana", "kopi pahit 7 gelas").unwrap());
    }

    #[test]
    fn same_login_on_two_devices_agrees_on_every_key() {
        let (pc, laptop) = (account("Ana", "rahasia"), account("ana ", "rahasia"));
        assert_eq!(pc.host_key(&[7; 16]), laptop.host_key(&[7; 16]));
        assert_eq!(pc.list_key(), laptop.list_key());
        assert_eq!(pc.proof(&[1; 32]), laptop.proof(&[1; 32]));
        assert_eq!(laptop.open(&pc.seal(b"PC Rumah")).unwrap(), b"PC Rumah");
        assert_eq!(pc.code(), laptop.code());
        assert!(pc.code().len() == 4 && pc.code().parse::<u16>().is_ok());
    }

    #[test]
    fn another_password_shares_nothing() {
        let (mine, other) = (account("ana", "rahasia"), account("ana", "Rahasia"));
        assert_ne!(mine.host_key(&[7; 16]), other.host_key(&[7; 16]));
        assert_ne!(mine.list_key(), other.list_key());
        assert_ne!(mine.code(), other.code());
        assert_ne!(mine.proof(&[1; 32]), other.proof(&[1; 32]));
        assert_eq!(other.open(&mine.seal(b"PC Rumah")), None);
    }

    #[test]
    fn every_pc_and_every_connection_gets_its_own_value() {
        let a = account("ana", "rahasia");
        assert_ne!(a.host_key(&[1; 16]), a.host_key(&[2; 16]));
        assert_ne!(a.proof(&[1; 32]), a.proof(&[2; 32]));
        assert_ne!(a.host_key(&[1; 16]), a.list_key());
        assert_ne!(a.seal(b"PC"), a.seal(b"PC"), "same name must not look the same twice");
    }

    #[test]
    fn sealed_text_hides_the_name_and_refuses_changes() {
        let a = account("ana", "rahasia");
        let mut sealed = a.seal(b"PC Rumah");
        assert!(!sealed.windows(3).any(|w| w == b"Rum"));
        *sealed.last_mut().unwrap() ^= 1;
        assert_eq!(a.open(&sealed), None);
        assert_eq!(a.open(b"short"), None);
    }

    #[test]
    fn guessing_a_password_is_slow() {
        let secret = derive_account_secret("ana", "rahasia");
        let start = std::time::Instant::now();
        Account::from_secret(&secret);
        assert!(start.elapsed().as_millis() >= 20, "took only {:?}", start.elapsed());
    }
}
