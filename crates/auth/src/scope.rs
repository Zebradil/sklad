use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    #[serde(rename = "kb:read")]
    KbRead,
    #[serde(rename = "kb:write")]
    KbWrite,
    #[serde(rename = "kb:admin")]
    KbAdmin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::KbRead => "kb:read",
            Scope::KbWrite => "kb:write",
            Scope::KbAdmin => "kb:admin",
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Scope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "kb:read" => Ok(Scope::KbRead),
            "kb:write" => Ok(Scope::KbWrite),
            "kb:admin" => Ok(Scope::KbAdmin),
            other => Err(format!("unknown scope: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scopes(Vec<Scope>);

impl Scopes {
    pub fn new(scopes: Vec<Scope>) -> Self {
        Self(scopes)
    }

    pub fn contains(&self, scope: Scope) -> bool {
        self.0.contains(&scope)
    }

    pub fn as_slice(&self) -> &[Scope] {
        &self.0
    }

    pub fn to_space_separated(&self) -> String {
        self.0
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn from_space_separated(s: &str) -> Result<Self, String> {
        let scopes = s
            .split_whitespace()
            .map(Scope::from_str)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self(scopes))
    }
}

impl fmt::Display for Scopes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_space_separated())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_space_separated() {
        let scopes = Scopes::new(vec![Scope::KbRead, Scope::KbWrite]);
        let s = scopes.to_space_separated();
        assert_eq!(s, "kb:read kb:write");
        let parsed = Scopes::from_space_separated(&s).unwrap();
        assert_eq!(parsed, scopes);
    }

    #[test]
    fn contains_check() {
        let scopes = Scopes::new(vec![Scope::KbRead]);
        assert!(scopes.contains(Scope::KbRead));
        assert!(!scopes.contains(Scope::KbWrite));
    }
}
