//! Unicode-correct Windows registry access (replaces the original `reg.exe /s` text scraping).
#![cfg(windows)]

use std::collections::HashMap;

use winreg::enums::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_QWORD, REG_SZ,
};
use winreg::{RegKey, RegValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    Hkcu,
    Hklm,
}

impl Hive {
    pub fn prefix(self) -> &'static str {
        match self {
            Hive::Hkcu => "HKEY_CURRENT_USER",
            Hive::Hklm => "HKEY_LOCAL_MACHINE",
        }
    }
    fn predef(self) -> RegKey {
        match self {
            Hive::Hkcu => RegKey::predef(HKEY_CURRENT_USER),
            Hive::Hklm => RegKey::predef(HKEY_LOCAL_MACHINE),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegPath {
    pub hive: Hive,
    pub subkey: String,
}

impl RegPath {
    pub fn new(hive: Hive, subkey: &str) -> Self {
        Self { hive, subkey: subkey.to_string() }
    }

    /// Full display path, e.g. `HKEY_LOCAL_MACHINE\SOFTWARE\...\Key`.
    pub fn display(&self) -> String {
        if self.subkey.is_empty() {
            self.hive.prefix().to_string()
        } else {
            format!("{}\\{}", self.hive.prefix(), self.subkey)
        }
    }

    fn child(&self, name: &str) -> Self {
        Self {
            hive: self.hive,
            subkey: if self.subkey.is_empty() {
                name.to_string()
            } else {
                format!("{}\\{}", self.subkey, name)
            },
        }
    }
}

#[derive(Debug, Clone)]
pub enum RegData {
    Sz(String),
    Dword(u32),
    Qword(u64),
    Binary(Vec<u8>),
    Other,
}

#[derive(Debug, Clone)]
pub struct RegVal {
    pub data: RegData,
}

#[derive(Debug, Clone)]
pub struct RegKeyData {
    pub path: String,
    pub values: HashMap<String, RegVal>,
}

impl RegVal {
    pub fn as_str(&self) -> Option<&str> {
        match &self.data {
            RegData::Sz(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match &self.data {
            RegData::Dword(n) => Some(*n),
            RegData::Qword(n) => Some(*n as u32),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match &self.data {
            RegData::Binary(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

fn decode_utf16z(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn decode(rv: &RegValue) -> RegData {
    match rv.vtype {
        REG_SZ | REG_EXPAND_SZ => RegData::Sz(decode_utf16z(&rv.bytes)),
        REG_DWORD => {
            if rv.bytes.len() >= 4 {
                RegData::Dword(u32::from_le_bytes([rv.bytes[0], rv.bytes[1], rv.bytes[2], rv.bytes[3]]))
            } else {
                RegData::Other
            }
        }
        REG_QWORD => {
            if rv.bytes.len() >= 8 {
                let mut b = [0u8; 8];
                b.copy_from_slice(&rv.bytes[..8]);
                RegData::Qword(u64::from_le_bytes(b))
            } else {
                RegData::Other
            }
        }
        REG_BINARY => RegData::Binary(rv.bytes.to_vec()),
        _ => RegData::Other,
    }
}

fn read_values(key: &RegKey) -> HashMap<String, RegVal> {
    let mut values = HashMap::new();
    for item in key.enum_values() {
        if let Ok((name, value)) = item {
            values.insert(name, RegVal { data: decode(&value) });
        }
    }
    values
}

/// One key with its values. `None` when the key does not exist or cannot be read.
pub fn query_key(path: &RegPath) -> Option<RegKeyData> {
    let key = path.hive.predef().open_subkey_with_flags(&path.subkey, KEY_READ).ok()?;
    Some(RegKeyData { path: path.display(), values: read_values(&key) })
}

/// Recursively lists keys with at least one value (like `reg query <key> /s`). Missing keys yield [].
pub fn query_tree(path: &RegPath) -> Vec<RegKeyData> {
    let mut out = Vec::new();
    collect_tree(path, &mut out, 0);
    out
}

fn collect_tree(path: &RegPath, out: &mut Vec<RegKeyData>, depth: usize) {
    if depth > 32 {
        return;
    }
    let Ok(key) = path.hive.predef().open_subkey_with_flags(&path.subkey, KEY_READ) else {
        return;
    };
    let values = read_values(&key);
    if !values.is_empty() {
        out.push(RegKeyData { path: path.display(), values });
    }
    for child in key.enum_keys().flatten() {
        collect_tree(&path.child(&child), out, depth + 1);
    }
}

