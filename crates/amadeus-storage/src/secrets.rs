use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Default)]
pub struct SecretRegistry {
    inner: Arc<RwLock<Vec<String>>>,
}

impl SecretRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.iter().any(|s| s == secret) {
            guard.push(secret.to_owned());
            // Longest secrets first so prefixes/substrings cannot leave partial leaks
            guard.sort_by_key(|b| std::cmp::Reverse(b.len()));
        }
    }

    pub fn register_many<I, S>(&self, secrets: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut changed = false;
        for secret in secrets {
            let s = secret.as_ref();
            if !s.is_empty() && !guard.iter().any(|existing| existing == s) {
                guard.push(s.to_owned());
                changed = true;
            }
        }
        if changed {
            guard.sort_by_key(|b| std::cmp::Reverse(b.len()));
        }
    }

    pub fn redact(&self, input: &str) -> String {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_empty() {
            return input.to_owned();
        }
        let mut out = input.to_owned();
        for secret in guard.iter() {
            if !secret.is_empty() && out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "[REDACTED]");
            }
        }
        out
    }

    pub fn clear(&self) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }
}
