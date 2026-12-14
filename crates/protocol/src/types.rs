use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;

use crate::constants::MAX_MEMO_BYTES;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("invalid hive account name: {0}")]
    InvalidAccount(String),
    #[error("invalid token symbol: {0}")]
    InvalidSymbol(String),
    #[error("invalid pool id: {0}")]
    InvalidPoolId(String),
    #[error("invalid amount: {0}")]
    InvalidAmount(String),
    #[error("invalid payload: {0}")]
    InvalidPayload(String),
    #[error("math overflow")]
    Overflow,
    #[error("division by zero")]
    DivisionByZero,
    #[error("insufficient liquidity")]
    InsufficientLiquidity,
    #[error("insufficient output amount")]
    InsufficientOutput,
    #[error("zero amount")]
    ZeroAmount,
}

/// Serde helpers to serialize/deserialize `u128` as exact base-10 strings in JSON.
pub mod u128_str {
    use super::*;

    pub fn serialize<S: Serializer>(val: &u128, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&val.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
        let s = String::deserialize(d)?;
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(serde::de::Error::custom("expected base-10 unsigned integer string"));
        }
        s.parse::<u128>().map_err(serde::de::Error::custom)
    }
}

pub mod opt_u128_str {
    use super::*;

    pub fn serialize<S: Serializer>(val: &Option<u128>, s: S) -> Result<S::Ok, S::Error> {
        match val {
            Some(v) => s.serialize_some(&v.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u128>, D::Error> {
        let opt = Option::<String>::deserialize(d)?;
        match opt {
            None => Ok(None),
            Some(s) => {
                if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(serde::de::Error::custom("expected base-10 unsigned integer string"));
                }
                s.parse::<u128>().map(Some).map_err(serde::de::Error::custom)
            }
        }
    }
}

/// Validated Hive L1 account name (3..=16 lowercase chars, Hive segment rules).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct AccountName(String);

impl AccountName {
    pub fn parse(raw: &str) -> Result<Self, ProtocolError> {
        if raw.len() < 3 || raw.len() > 16 {
            return Err(ProtocolError::InvalidAccount(raw.to_string()));
        }
        for seg in raw.split('.') {
            if seg.len() < 3 {
                return Err(ProtocolError::InvalidAccount(raw.to_string()));
            }
            let bytes = seg.as_bytes();
            if !bytes[0].is_ascii_lowercase() {
                return Err(ProtocolError::InvalidAccount(raw.to_string()));
            }
            if !(bytes[bytes.len() - 1].is_ascii_lowercase()
                || bytes[bytes.len() - 1].is_ascii_digit())
            {
                return Err(ProtocolError::InvalidAccount(raw.to_string()));
            }
            if !bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
            {
                return Err(ProtocolError::InvalidAccount(raw.to_string()));
            }
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AccountName {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Validated uppercase token symbol (`^[A-Z][A-Z0-9]{1,9}$`, length 2..=10).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Symbol(String);

impl Symbol {
    pub fn parse(raw: &str) -> Result<Self, ProtocolError> {
        let bytes = raw.as_bytes();
        if bytes.len() < 2 || bytes.len() > 10 {
            return Err(ProtocolError::InvalidSymbol(raw.to_string()));
        }
        if !bytes[0].is_ascii_uppercase() {
            return Err(ProtocolError::InvalidSymbol(raw.to_string()));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(ProtocolError::InvalidSymbol(raw.to_string()));
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Symbol {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Canonical AMM pool identifier `<token_a>:<token_b>` with `token_a < token_b`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PoolId(String);

impl PoolId {
    pub fn canonical(a: &Symbol, b: &Symbol) -> Result<(Self, Symbol, Symbol, bool), ProtocolError> {
        if a == b {
            return Err(ProtocolError::InvalidPoolId("identical tokens".into()));
        }
        if a < b {
            Ok((
                Self(format!("{}:{}", a.as_str(), b.as_str())),
                a.clone(),
                b.clone(),
                false,
            ))
        } else {
            Ok((
                Self(format!("{}:{}", b.as_str(), a.as_str())),
                b.clone(),
                a.clone(),
                true,
            ))
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ProtocolError> {
        let mut parts = raw.split(':');
        let a = parts
            .next()
            .ok_or_else(|| ProtocolError::InvalidPoolId(raw.to_string()))?;
        let b = parts
            .next()
            .ok_or_else(|| ProtocolError::InvalidPoolId(raw.to_string()))?;
        if parts.next().is_some() {
            return Err(ProtocolError::InvalidPoolId(raw.to_string()));
        }
        let sa = Symbol::parse(a)?;
        let sb = Symbol::parse(b)?;
        if sa >= sb {
            return Err(ProtocolError::InvalidPoolId(raw.to_string()));
        }
        Ok(Self(format!("{}:{}", sa.as_str(), sb.as_str())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PoolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PoolId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Native Hive L1 asset (`HIVE` or `HBD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum L1Asset {
    Hive,
    Hbd,
}

impl L1Asset {
    pub fn as_str(&self) -> &'static str {
        match self {
            L1Asset::Hive => "HIVE",
            L1Asset::Hbd => "HBD",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, ProtocolError> {
        match s {
            "HIVE" => Ok(L1Asset::Hive),
            "HBD" => Ok(L1Asset::Hbd),
            _ => Err(ProtocolError::InvalidAmount(format!("unsupported L1 asset: {s}"))),
        }
    }
}

impl fmt::Display for L1Asset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parse a Hive L1 amount string such as `"50.000 HIVE"` or `"1.250 HBD"` into `(raw_u128, L1Asset)`.
pub fn parse_hive_l1_amount(raw: &str) -> Result<(u128, L1Asset), ProtocolError> {
    let mut parts = raw.split_whitespace();
    let num = parts
        .next()
        .ok_or_else(|| ProtocolError::InvalidAmount(raw.to_string()))?;
    let asset_str = parts
        .next()
        .ok_or_else(|| ProtocolError::InvalidAmount(raw.to_string()))?;
    if parts.next().is_some() {
        return Err(ProtocolError::InvalidAmount(raw.to_string()));
    }
    let asset = L1Asset::parse_str(asset_str)?;
    let (whole, frac) = num
        .split_once('.')
        .ok_or_else(|| ProtocolError::InvalidAmount(raw.to_string()))?;
    if frac.len() != 3 || !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProtocolError::InvalidAmount(raw.to_string()));
    }
    let w: u128 = whole
        .parse()
        .map_err(|_| ProtocolError::InvalidAmount(raw.to_string()))?;
    let f: u128 = frac
        .parse()
        .map_err(|_| ProtocolError::InvalidAmount(raw.to_string()))?;
    let total = w
        .checked_mul(1_000)
        .and_then(|v| v.checked_add(f))
        .ok_or(ProtocolError::Overflow)?;
    Ok((total, asset))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenMode {
    Standard,
    L1Backed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMetadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub icon_url: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub description: String,
}

impl TokenMetadata {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.name.len() > 64
            || self.icon_url.len() > 256
            || self.website.len() > 256
            || self.description.len() > 512
        {
            return Err(ProtocolError::InvalidPayload("token metadata exceeds max length".into()));
        }
        Ok(())
    }
}

pub fn validate_opt_memo(memo: &Option<String>) -> Result<(), ProtocolError> {
    if let Some(m) = memo {
        if m.len() > MAX_MEMO_BYTES {
            return Err(ProtocolError::InvalidPayload("memo exceeds 256 bytes".into()));
        }
    }
    Ok(())
}

/// Decoded Hive L1 block containing only fields relevant to HiveDEX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiveBlock {
    pub block_num: u64,
    pub block_id: String,
    pub timestamp: String,
    pub witness: String,
    pub transactions: Vec<HiveTransaction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiveTransaction {
    pub tx_id: String,
    pub operations: Vec<HiveOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HiveOperation {
    CustomJson(CustomJsonOp),
    Transfer(L1TransferOp),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomJsonOp {
    pub id: String,
    pub required_auths: Vec<String>,
    pub required_posting_auths: Vec<String>,
    pub json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct L1TransferOp {
    pub from: String,
    pub to: String,
    pub amount_raw: u128,
    pub asset: L1Asset,
    pub memo: String,
}
