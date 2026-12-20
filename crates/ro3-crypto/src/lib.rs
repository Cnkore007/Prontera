//! Cryptography, compression and handshake for the RO3 Phonest gates.
//!
//! The client's channel protocol is fixed: an RSA-OAEP(SHA-1) key exchange, then a
//! zlib stream and an RC4 keystream in each direction. RC4 is required by the client
//! and cannot be replaced; it protects against casual sniffing, not a determined
//! observer.

use std::io::{self, Write};
use std::path::Path;

use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress};
use prost::Message;
use rand::RngCore;
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey};
use rsa::pkcs8::LineEnding;
use rsa::{Oaep, RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;

pub use ro3_proto::phonest::EncryptKey;
pub use ro3_proto::phonest::EncryptKeyString;

/// Maximum plaintext produced by one inbound `StreamConverter::open` call (upstream PhonestChannel).
pub const MAX_INFLATE_OUTPUT: usize = 4 * 1024 * 1024;

/// Standard RC4 with a 256-byte state and no keystream drop.
///
/// The client starts using the keystream immediately, so no drop may be applied.
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8]) -> Self {
        assert!(!key.is_empty(), "RC4 key must not be empty");
        let mut s = [0u8; 256];
        for (k, slot) in s.iter_mut().enumerate() {
            *slot = k as u8;
        }
        let mut j = 0u8;
        for k in 0..256 {
            j = j.wrapping_add(s[k]).wrapping_add(key[k % key.len()]);
            s.swap(k, j as usize);
        }
        Self { s, i: 0, j: 0 }
    }

    pub fn apply(&mut self, data: &mut [u8]) {
        for byte in data.iter_mut() {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k =
                self.s[(self.s[self.i as usize].wrapping_add(self.s[self.j as usize])) as usize];
            *byte ^= k;
        }
    }
}

/// A persistent deflate stream plus an RC4 instance, one per direction.
///
/// Outbound frames are written into one zlib stream and synced (`Z_SYNC_FLUSH`) so the
/// peer can inflate each batch; the compressed bytes are then RC4-encrypted. Inbound
/// bytes are decrypted first, then inflated.
pub struct StreamConverter {
    encrypt: Rc4,
    decrypt: Rc4,
    deflater: ZlibEncoder<Vec<u8>>,
    inflater: Decompress,
}

impl StreamConverter {
    pub fn new(session_key: &[u8]) -> Self {
        Self {
            encrypt: Rc4::new(session_key),
            decrypt: Rc4::new(session_key),
            deflater: ZlibEncoder::new(Vec::new(), Compression::default()),
            inflater: Decompress::new(true),
        }
    }

    /// Deflates `frames`, flushes with a zlib sync marker and encrypts the result.
    pub fn seal(&mut self, frames: &[u8]) -> io::Result<Vec<u8>> {
        self.deflater.write_all(frames)?;
        self.deflater.flush()?;
        let mut packed = std::mem::take(self.deflater.get_mut());
        self.encrypt.apply(&mut packed);
        Ok(packed)
    }

    /// Decrypts `ciphertext` and returns everything the zlib stream can produce so far.
    /// Fails once a single call would produce more than [`MAX_INFLATE_OUTPUT`] bytes.
    pub fn open(&mut self, ciphertext: &[u8]) -> io::Result<Vec<u8>> {
        let mut plain = ciphertext.to_vec();
        self.decrypt.apply(&mut plain);
        let mut out = Vec::with_capacity(plain.len().saturating_mul(2).min(MAX_INFLATE_OUTPUT));
        let mut input = plain.as_slice();
        loop {
            let before_in = self.inflater.total_in();
            let before_out = self.inflater.total_out();
            let mut buf = [0u8; 16 * 1024];
            let status = self
                .inflater
                .decompress(input, &mut buf, FlushDecompress::None)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let consumed = (self.inflater.total_in() - before_in) as usize;
            let produced = (self.inflater.total_out() - before_out) as usize;
            if out.len().saturating_add(produced) > MAX_INFLATE_OUTPUT {
                return Err(io::Error::new(
                    io::ErrorKind::OutOfMemory,
                    "single inflate output exceeds 4 MiB",
                ));
            }
            out.extend_from_slice(&buf[..produced]);
            input = &input[consumed..];
            if let flate2::Status::StreamEnd = status {
                break;
            }
            if consumed == 0 && produced == 0 {
                break;
            }
        }
        Ok(out)
    }
}

/// The server's gate RSA key pair and the `EncryptKey` handshake.
pub struct GateCrypto {
    private: RsaPrivateKey,
    public_pem: String,
}

impl GateCrypto {
    /// Loads `gate_rsa_private.pem` from `dir`, or generates a new 2048-bit key.
    /// The PKCS#1 public PEM is written as `gate_rsa_public.pem`.
    pub fn load_or_create(dir: &Path) -> Result<Self, CryptoError> {
        ro3_private_files::ensure_private_dir(dir)?;
        let private_path = dir.join("gate_rsa_private.pem");
        let private = if private_path.exists() {
            ro3_private_files::restrict_private_file_if_exists(&private_path)?;
            let pem = std::fs::read_to_string(&private_path)?;
            let key = RsaPrivateKey::from_pkcs1_pem(&pem)?;
            key.validate()?;
            key
        } else {
            let mut rng = rand::thread_rng();
            let key = RsaPrivateKey::new(&mut rng, 2048)?;
            let pem = key.to_pkcs1_pem(LineEnding::LF)?;
            ro3_private_files::write_private_file_atomic(&private_path, pem.as_bytes())?;
            tracing::info!(path = %private_path.display(), "generated a new gate RSA key");
            key
        };
        let public = RsaPublicKey::from(&private);
        let public_pem = public.to_pkcs1_pem(LineEnding::LF)?.to_string();
        ro3_private_files::write_private_file_atomic(
            &dir.join("gate_rsa_public.pem"),
            public_pem.as_bytes(),
        )?;
        Ok(Self {
            private,
            public_pem,
        })
    }

    pub fn public_key_pem(&self) -> &str {
        &self.public_pem
    }

    /// A non-negative 63-bit handshake token. It travels in cleartext and is checked
    /// again inside the RSA-encrypted `EncryptKey`, binding both directions.
    pub fn new_handshake_token() -> i64 {
        (rand::thread_rng().next_u64() & i64::MAX as u64) as i64
    }

    /// Recovers the 20-byte RC4 session key the client placed inside the RSA envelope.
    pub fn open_session_key(
        &self,
        key_string: &EncryptKeyString,
        expected_token: i64,
    ) -> Result<Vec<u8>, CryptoError> {
        let plain = self
            .private
            .decrypt(Oaep::new::<Sha1>(), &key_string.key_string)
            .map_err(|_| CryptoError::Decrypt)?;
        let key = EncryptKey::decode(plain.as_slice()).map_err(|_| CryptoError::Malformed)?;
        if key.token != expected_token {
            return Err(CryptoError::TokenMismatch);
        }
        if key.key.is_empty() {
            return Err(CryptoError::EmptyKey);
        }
        Ok(key.key.clone())
    }

    /// Test helper: what a client does with the server's public key. Not used by the server.
    pub fn seal_session_key(
        &self,
        key: &[u8],
        token: i64,
        mut rng: impl RngCore + rand::CryptoRng,
    ) -> Result<EncryptKeyString, CryptoError> {
        let public = RsaPublicKey::from(&self.private);
        let envelope = EncryptKey {
            head_padding: vec![0; 8],
            key: key.to_vec(),
            token,
            tail_padding: vec![0; 8],
        };
        let ciphertext =
            public.encrypt(&mut rng, Oaep::new::<Sha1>(), &envelope.encode_to_vec())?;
        Ok(EncryptKeyString {
            key_string: ciphertext,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("rsa: {0}")]
    Rsa(#[from] rsa::Error),
    #[error("rsa pem: {0}")]
    Pem(#[from] rsa::pkcs1::Error),
    #[error("session key could not be decrypted")]
    Decrypt,
    #[error("session key envelope is malformed")]
    Malformed,
    #[error("handshake token mismatch")]
    TokenMismatch,
    #[error("empty session key")]
    EmptyKey,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_known_answer() {
        // The classic RC4 test vector: key "Key", plaintext "Plaintext".
        let mut data = b"Plaintext".to_vec();
        Rc4::new(b"Key").apply(&mut data);
        assert_eq!(data, [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
    }

    #[test]
    fn stream_converter_round_trips_across_batches() {
        let mut tx = StreamConverter::new(b"0123456789abcdefghij");
        let mut rx = StreamConverter::new(b"0123456789abcdefghij");
        for batch in [b"first frame".as_slice(), b"second frame".as_slice()] {
            let sealed = tx.seal(batch).unwrap();
            let opened = rx.open(&sealed).unwrap();
            assert_eq!(opened, batch);
        }
    }

    #[test]
    fn stream_converter_enforces_the_single_call_output_limit() {
        let key = b"0123456789abcdefghij";
        let mut tx = StreamConverter::new(key);
        let mut rx = StreamConverter::new(key);
        let exact = tx.seal(&vec![0; MAX_INFLATE_OUTPUT]).unwrap();
        assert_eq!(rx.open(&exact).unwrap().len(), MAX_INFLATE_OUTPUT);

        let mut tx = StreamConverter::new(key);
        let mut rx = StreamConverter::new(key);
        let oversized = tx.seal(&vec![0; MAX_INFLATE_OUTPUT + 1]).unwrap();
        let error = rx.open(&oversized).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::OutOfMemory);
    }

    #[test]
    fn handshake_recovers_the_session_key() {
        let dir = std::env::temp_dir().join(format!("ro3crypto-{}", std::process::id()));
        let crypto = GateCrypto::load_or_create(&dir).unwrap();
        let token = GateCrypto::new_handshake_token();
        let key = b"0123456789abcdefghij".to_vec();
        let sealed = crypto
            .seal_session_key(&key, token, rand::thread_rng())
            .unwrap();
        assert_eq!(crypto.open_session_key(&sealed, token).unwrap(), key);
        assert!(matches!(
            crypto.open_session_key(&sealed, token + 1),
            Err(CryptoError::TokenMismatch)
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let private_path = dir.join("gate_rsa_private.pem");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
            std::fs::set_permissions(&private_path, std::fs::Permissions::from_mode(0o666))
                .unwrap();
            let _ = GateCrypto::load_or_create(&dir).unwrap();
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&private_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
