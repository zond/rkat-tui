//! Credentials of the built-in provider endpoints.
//!
//! Sessions resolve their own credentials through the factory (realm auth
//! bindings, the token store, the environment). The TUI only needs them for
//! two things the engine does not do: deciding which built-in endpoints exist
//! and calling their list-models endpoints for the `/model` picker.
//! [`resolve_builtin`] answers both from upstream's own connection
//! resolution ([`resolve_auth_binding_or_default_for_provider`]): the realm's
//! binding for the provider when it has one, else the synthetic environment
//! default (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` /
//! `GOOGLE_API_KEY`, each also as `RKAT_<NAME>`).

use meerkat_core::connection::{
    CredentialSourceSpec, RealmId, resolve_auth_binding_or_default_for_provider,
};
use meerkat_core::{Config, Provider};

use crate::endpoints::SecretString;

/// Resolved credentials for one provider endpoint. `Debug` redacts the
/// key ([`SecretString`] does).
#[derive(Clone, Debug)]
pub struct ProviderCredentials {
    /// The provider (wire dialect) these credentials belong to.
    pub provider: Provider,
    /// API key (never logged; exposed only into request headers).
    pub api_key: SecretString,
    /// Optional base URL override.
    pub base_url: Option<String>,
}

/// What a built-in endpoint resolves to. `Debug` redacts the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltinCredentials {
    /// The key, when the source is one the TUI can read itself (an
    /// environment variable or an inline secret). `None` for token-store,
    /// OAuth, command and external sources: sessions still resolve those
    /// through the factory, but the model list cannot be fetched.
    pub api_key: Option<SecretString>,
    /// The binding's base URL override.
    pub base_url: Option<String>,
}

/// The built-in endpoint of `provider`, if it exists: a binding for the
/// provider on `realm`'s chain, or the environment default when its variable
/// is set. `env` looks environment variables up.
#[must_use]
pub fn resolve_builtin(
    config: &Config,
    provider: Provider,
    realm: Option<&RealmId>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<BuiltinCredentials> {
    let target =
        resolve_auth_binding_or_default_for_provider(config, provider, None, realm, true).ok()?;
    let api_key = match &target.auth_profile.source {
        CredentialSourceSpec::Env { env: var, fallback } => std::iter::once(var)
            .chain(fallback)
            .find_map(|name| env_value(env, name).map(SecretString::new)),
        CredentialSourceSpec::InlineSecret { secret } => Some(SecretString::new(secret.clone())),
        _ => None,
    };
    // The environment default without its variable is no endpoint at all.
    if target.auth_binding.is_env_default() && api_key.is_none() {
        return None;
    }
    Some(BuiltinCredentials {
        api_key,
        base_url: target.backend.base_url,
    })
}

/// The environment variables the built-in provider endpoints read their
/// keys from, as the engine's connection resolution names them (the
/// synthetic environment default of each provider and the variables of
/// `realm`'s bindings for it), each also as `RKAT_<name>`: names, never
/// values. What an MCP server's URL or header may not name
/// ([`super::mcp_import`]).
#[must_use]
pub fn builtin_key_variables(config: &Config, realm: Option<&RealmId>) -> Vec<String> {
    let mut names = Vec::new();
    for provider in [Provider::Anthropic, Provider::OpenAI, Provider::Gemini] {
        for chain in [None, realm] {
            let Ok(target) =
                resolve_auth_binding_or_default_for_provider(config, provider, None, chain, true)
            else {
                continue;
            };
            if let CredentialSourceSpec::Env { env, fallback } = &target.auth_profile.source {
                for name in std::iter::once(env).chain(fallback) {
                    let prefixed = if name.starts_with("RKAT_") {
                        None
                    } else {
                        Some(format!("RKAT_{name}"))
                    };
                    names.extend(std::iter::once(name.clone()).chain(prefixed));
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// `RKAT_<name>`, else `<name>`, ignoring blank values.
fn env_value(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    let prefixed = (!name.starts_with("RKAT_")).then(|| format!("RKAT_{name}"));
    prefixed
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(name))
        .find_map(|key| env(key).filter(|value| !value.trim().is_empty()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn api_key_never_debugs() {
        let creds = ProviderCredentials {
            provider: Provider::Anthropic,
            api_key: SecretString::new("sk-very-secret"),
            base_url: None,
        };
        assert!(!format!("{creds:?}").contains("sk-very-secret"));
        let builtin = BuiltinCredentials {
            api_key: Some(SecretString::new("sk-very-secret")),
            base_url: None,
        };
        assert!(!format!("{builtin:?}").contains("sk-very-secret"));
    }

    #[test]
    fn builtins_come_from_the_environment_default() {
        let config = Config::default();
        let env = |key: &str| match key {
            "ANTHROPIC_API_KEY" => Some("sk-ant".to_string()),
            "RKAT_GOOGLE_API_KEY" => Some("g-key".to_string()),
            "OPENAI_API_KEY" => Some("  ".to_string()),
            _ => None,
        };
        let anthropic = resolve_builtin(&config, Provider::Anthropic, None, &env).unwrap();
        assert_eq!(
            anthropic.api_key.as_ref().map(SecretString::expose),
            Some("sk-ant")
        );
        assert!(anthropic.base_url.is_none());
        // A blank variable is no key; Gemini falls back to GOOGLE_API_KEY.
        assert!(resolve_builtin(&config, Provider::OpenAI, None, &env).is_none());
        let gemini = resolve_builtin(&config, Provider::Gemini, None, &env).unwrap();
        assert_eq!(
            gemini.api_key.as_ref().map(SecretString::expose),
            Some("g-key")
        );
        assert!(resolve_builtin(&config, Provider::Anthropic, None, &|_| None).is_none());
    }

    /// The variables the built-ins read their keys from, as the engine
    /// names them, each with its `RKAT_` form.
    #[test]
    fn the_builtin_key_variables_are_the_engines() {
        let names = builtin_key_variables(&Config::default(), None);
        for name in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "RKAT_OPENAI_API_KEY",
            "RKAT_GOOGLE_API_KEY",
        ] {
            assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
        }
    }
}
