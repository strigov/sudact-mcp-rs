//! Авторизация HTTP-входов (architecture.md, 12.2).
//!
//! - `/mcp` — `Authorization: Bearer`; сервер хранит только SHA-256 токенов и
//!   сравнивает за постоянное время.
//! - `/c/<секрет>/mcp` — секретный путь; сравнение тоже за постоянное время.
//!
//! Ни токен, ни секрет, ни их хэши не попадают в журнал.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// SHA-256 токена в шестнадцатеричном виде — то, что кладут в `SUDACT_TOKEN_HASHES`.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.trim().as_bytes()))
}

/// Разбирает список хэшей (hex, 64 символа). Ошибка — с номером плохого значения.
pub fn parse_token_hashes(list: &[String]) -> Result<Vec<[u8; 32]>, String> {
    let mut out = Vec::new();
    for (i, s) in list.iter().enumerate() {
        let s = s.trim();
        if s.is_empty() {
            continue;
        }
        let bytes = hex::decode(s)
            .map_err(|_| format!("SUDACT_TOKEN_HASHES: значение №{} — не hex", i + 1))?;
        let arr: [u8; 32] = bytes.try_into().map_err(|_| {
            format!(
                "SUDACT_TOKEN_HASHES: значение №{} — не SHA-256 (нужно 64 hex-символа)",
                i + 1
            )
        })?;
        out.push(arr);
    }
    Ok(out)
}

/// Проверяет секрет пути: 32 байта и больше в hex (не короче 64 символов).
pub fn validate_secret(secret: &str) -> Result<(), String> {
    let s = secret.trim();
    if s.len() < 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "SUDACT_SECRET_PATH: нужно не меньше 64 hex-символов (32 случайных байта: openssl rand -hex 32)"
                .into(),
        );
    }
    Ok(())
}

/// Проверка Bearer-токена против набора хэшей за постоянное время.
#[derive(Debug, Clone, Default)]
pub struct BearerCheck {
    hashes: Vec<[u8; 32]>,
}

impl BearerCheck {
    pub fn new(hashes: Vec<[u8; 32]>) -> Self {
        BearerCheck { hashes }
    }

    pub fn is_configured(&self) -> bool {
        !self.hashes.is_empty()
    }

    /// Проверяет значение заголовка `Authorization`.
    pub fn check_header(&self, header: Option<&str>) -> bool {
        let Some(h) = header else {
            return false;
        };
        let h = h.trim();
        let token = match h.split_once(' ') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
            _ => return false,
        };
        if token.is_empty() {
            return false;
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        // Сравниваем со всеми хэшами, не останавливаясь на первом совпадении.
        let mut ok = subtle::Choice::from(0u8);
        for h in &self.hashes {
            ok |= h.ct_eq(&digest);
        }
        bool::from(ok)
    }
}

/// Сравнение секрета пути за постоянное время (по длине — тоже без раннего выхода по содержимому).
pub fn secret_matches(expected: &str, got: &str) -> bool {
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(got.as_bytes());
    bool::from(a.ct_eq(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer() {
        let token = "s3cr3t-token-value";
        let hashes = parse_token_hashes(&[hash_token(token)]).unwrap();
        let c = BearerCheck::new(hashes);
        assert!(c.check_header(Some(&format!("Bearer {token}"))));
        assert!(c.check_header(Some(&format!("bearer   {token}  "))));
        assert!(!c.check_header(Some("Bearer wrong")));
        assert!(!c.check_header(Some(token)));
        assert!(!c.check_header(Some("Basic abc")));
        assert!(!c.check_header(None));
        assert!(!BearerCheck::default().check_header(Some(&format!("Bearer {token}"))));
    }

    #[test]
    fn hashes_parsing() {
        assert!(parse_token_hashes(&["zz".into()]).is_err());
        assert!(parse_token_hashes(&["abcd".into()]).is_err());
        assert_eq!(parse_token_hashes(&["".into()]).unwrap().len(), 0);
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn secrets() {
        let s = "a".repeat(64);
        assert!(validate_secret(&s).is_ok());
        assert!(validate_secret("short").is_err());
        assert!(validate_secret(&"g".repeat(64)).is_err());
        assert!(secret_matches(&s, &s));
        assert!(!secret_matches(&s, &"b".repeat(64)));
    }
}
