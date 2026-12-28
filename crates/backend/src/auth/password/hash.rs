//! Local administrator credentials for both browser login and device approval.
use anyhow::{Context as _, Result};
use argon2::{Argon2, PasswordVerifier as _, password_hash::PasswordHash};
use mcf::{Base64, PasswordHashRef};
use sha_crypt::{PasswordVerifier as _, ShaCrypt};
use yescrypt::Yescrypt;

enum Hash<'a> {
    Argon2id(Box<PasswordHash<'a>>),
    Yescrypt(&'a PasswordHashRef),
    ShaCrypt(&'a PasswordHashRef),
}

fn parse(value: &str) -> Option<Hash<'_>> {
    if value.starts_with("$argon2id$") {
        let hash = PasswordHash::new(value).ok()?;
        hash.salt?;
        hash.hash?;
        return Some(Hash::Argon2id(Box::new(hash)));
    }

    let hash = PasswordHashRef::new(value).ok()?;
    let fields = hash.fields().take(4).collect::<Vec<_>>();
    let (kind, digest, expected_len) = match (hash.id(), fields.as_slice()) {
        ("y", [params, salt, digest]) => {
            params.as_str().parse::<yescrypt::Params>().ok()?;
            salt.decode_base64_into(Base64::Crypt, &mut [0; 64]).ok()?;
            // Linux yescrypt always stores a 32-byte digest.
            (Hash::Yescrypt(hash), digest, 32)
        }
        ("5" | "6", [salt, digest] | [_, salt, digest]) => {
            if fields.len() == 3 {
                fields[0].as_str().parse::<sha_crypt::Params>().ok()?;
            }
            let salt = salt.as_str();
            if salt.len() > 16
                || !salt
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'/'))
            {
                return None;
            }
            let len = if hash.id() == "5" { 32 } else { 64 };
            (Hash::ShaCrypt(hash), digest, len)
        }
        _ => return None,
    };
    let mut buffer = [0; 64];
    let bytes = digest.decode_base64_into(Base64::Crypt, &mut buffer).ok()?;
    (bytes.len() == expected_len).then_some(kind)
}

pub(in crate::auth) fn validate_password_hash(value: &str) -> Result<()> {
    parse(value).context(
        "invalid admin password_hash, expected Argon2id, yescrypt, SHA-512-crypt or SHA-256-crypt",
    )?;
    Ok(())
}

pub(in crate::auth) fn verify(value: &str, password: &str) -> bool {
    let password = password.as_bytes();
    match parse(value) {
        Some(Hash::Argon2id(hash)) => Argon2::default().verify_password(password, &hash).is_ok(),
        Some(Hash::Yescrypt(hash)) => Yescrypt::default().verify_password(password, hash).is_ok(),
        Some(Hash::ShaCrypt(hash)) => ShaCrypt::default().verify_password(password, hash).is_ok(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_password_hash, verify};

    const PASSWORD: &str = "cfbrouter-test-password";

    #[test]
    fn native_hash_round_trip() {
        let hash = crate::auth::hash_password(PASSWORD).unwrap();
        assert!(verify(&hash, PASSWORD));
        assert!(!verify(&hash, "wrong password"));
    }

    #[test]
    fn linux_tool_hashes() {
        // Debian 13 mkpasswd (default, sha-512 -R 10000, sha-256), then openssl passwd -6 and -5.
        for hash in [
            "$y$j9T$ohAIziVwIjrzQAeA4Y88T.$XiiI.3yiQADUdnXYtSE42SpNhpThDH9cqpUH.DBqi70",
            "$6$rounds=10000$1msAzMJNhfDdB4YL$leGZr3jKuM5q0CbOcfkk/kpvgjYm2q/TEyxJ80wPRItBStcI9nLmYG6MaBCKWTysHKBIQtAZ9LENmkWQ.Dh2S0",
            "$5$8KGuI3fJeZfr3N23$TL.nEc67dDPYYjRIr0jCa7qQtF616ef/7aIG5K9u.18",
            "$6$pd3xudOC5xGgrpQw$PgvlTMJ1rpWyQezqAZj4F/4pi3DkT.hTpqy2Je4XyGI1FazGerN3NAmSd9GoJVTG8MnRZYA.2r/P81sfnLQ2m0",
            "$5$6CNqqEVgTVS98627$jQZ5fjcDZLIoQUcnDUYY7SMmLeW9RcCD//3WGQYtxDA",
        ] {
            validate_password_hash(hash).unwrap();
            assert!(verify(hash, PASSWORD), "{}", &hash[..3]);
            assert!(!verify(hash, "incorrect"));
        }
    }

    #[test]
    fn rejects_invalid_or_unsupported_hashes() {
        for hash in [
            "nope",
            "$1$salt$abc",
            "$y$j9T$c2FsdA$AA",
            "$6$rounds=oops$salt$abc",
            "$5$abc",
            "$argon2id$",
        ] {
            assert!(validate_password_hash(hash).is_err());
            assert!(!verify(hash, PASSWORD));
        }
    }
}
