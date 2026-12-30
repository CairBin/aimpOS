//! AIMP backup envelope v1. The version header is authenticated as associated data.
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use std::io::Write;
use std::path::Path;

const MAGIC: &[u8; 8] = b"AIMPBK01";
pub(super) fn encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}
pub(super) fn key() -> Result<[u8; 32], String> {
    let value = if let Some(path) = std::env::var_os("AIMP_BACKUP_KEY_FILE") {
        std::fs::read_to_string(path).map_err(|_| "无法读取 AIMP_BACKUP_KEY_FILE")?
    } else {
        std::env::var("AIMP_BACKUP_KEY")
            .map_err(|_| "未配置 AIMP_BACKUP_KEY_FILE 或 AIMP_BACKUP_KEY")?
    };
    let value = value.trim();
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("备份密钥需要 64 位十六进制字符串".into());
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).map_err(|_| "无效的备份密钥")?;
    }
    Ok(out)
}

pub fn generate_backup_key(path: &Path) -> Result<(), String> {
    let mut raw = [0; 32];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| "随机数生成失败")?;
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    for b in raw {
        write!(file, "{b:02x}").map_err(|e| e.to_string())?;
    }
    file.sync_all().map_err(|e| e.to_string())
}

fn cipher(key: &[u8; 32]) -> Result<LessSafeKey, String> {
    UnboundKey::new(&aead::AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| "无效的备份密钥".into())
}

pub(super) fn seal(mut zip: Vec<u8>, key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let mut iv = [0; 12];
    SystemRandom::new()
        .fill(&mut iv)
        .map_err(|_| "随机数生成失败")?;
    cipher(key)?
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::from(MAGIC), &mut zip)
        .map_err(|_| "备份加密失败")?;
    let mut out = Vec::with_capacity(20 + zip.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&zip);
    Ok(out)
}
pub(super) fn open(data: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, String> {
    if data.len() < 36 || !encrypted(data) {
        return Err("加密备份头不完整".into());
    }
    let iv = Nonce::try_assume_unique_for_key(&data[8..20]).map_err(|_| "无效的备份头")?;
    let mut body = data[20..].to_vec();
    let len = cipher(key)?
        .open_in_place(iv, Aad::from(MAGIC), &mut body)
        .map_err(|_| "备份密钥不匹配或密文已损坏")?
        .len();
    body.truncate(len);
    Ok(body)
}

pub(super) fn decode<'a>(name: &str, data: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>, String> {
    if encrypted(data) || name.ends_with(".aimpbak") {
        Ok(open(data, &key()?)?.into())
    } else {
        Ok(data.into())
    }
}

#[test]
fn encryption_authenticates_key_and_ciphertext() {
    let plain = b"secret metadata";
    let key = [17; 32];
    let mut a = seal(plain.to_vec(), &key).unwrap();
    assert_ne!(a, seal(plain.to_vec(), &key).unwrap());
    assert_eq!(open(&a, &key).unwrap(), plain);
    assert!(open(&a, &[18; 32]).is_err());
    a[22] ^= 1;
    assert!(open(&a, &key).is_err());
    assert!(open(&a[..19], &key).is_err());
}
