//! Resolve the selected role and its pricing for the session.

use api::endpoints::{Endpoints, Model, Profile};
use world::quota::Prices;

use crate::error::{Error, Result};

/// A runtime role (chat or host), resolved: profile, model and what is known about the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRole {
    pub profile: Profile,
    pub model: Model,
    pub reasoning: Option<String>,
}

impl ChatRole {
    pub fn accepts_document(&self, mime: &str) -> bool {
        match mime {
            "application/pdf" => self.model.sees(),
            "text/plain" => self.profile.wire_api != api::endpoints::WireApi::Chat,
            _ => false,
        }
    }

    /// The chat role of an endpoints file. A model the profile does not list is known
    /// only by name: no forced tool, no window, default prices.
    pub fn resolve(endpoints: &Endpoints) -> Result<Self> {
        Self::from_role(endpoints, &Self::roles(endpoints)?.chat, false)
    }

    /// The host role; the chat role where the file has none.
    pub fn resolve_host(endpoints: &Endpoints) -> Result<Self> {
        let roles = Self::roles(endpoints)?;
        Self::from_role(endpoints, roles.host.as_ref().unwrap_or(&roles.chat), true)
    }

    fn roles(endpoints: &Endpoints) -> Result<&api::endpoints::Roles> {
        endpoints.roles.as_ref().ok_or(Error::NoEndpoint)
    }

    fn from_role(endpoints: &Endpoints, role: &api::endpoints::Role, host: bool) -> Result<Self> {
        let profile = endpoints
            .profile(&role.profile)
            .ok_or(Error::NoEndpoint)?
            .clone();
        let mut model = model::resolve(&profile, &role.model);
        model.billing = Some(model.billing_for(host));
        Ok(Self {
            profile,
            model,
            reasoning: role.reasoning.clone(),
        })
    }

    /// Whether this role's model is billed per call rather than per token.
    pub fn per_request(&self) -> bool {
        self.model.per_request()
    }

    pub fn prices(&self) -> Option<Prices> {
        match (
            self.model.price_in,
            self.model.price_in_cached,
            self.model.price_out,
        ) {
            (Some(input), Some(cached_input), Some(output)) => Some(Prices {
                input,
                cached_input,
                output,
            }),
            _ => None,
        }
    }

    /// Price of writing a cache entry relative to the plain input price, where both
    /// are configured.
    pub fn cache_write_ratio(&self) -> Option<f64> {
        match (self.model.price_in, self.model.price_in_cache_write) {
            (Some(input), Some(write)) if input > 0.0 && write >= 0.0 => Some(write / input),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_resolve_pricing_and_unlisted_models() {
        let e = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='http://127.0.0.1:1/v1'\nwire_api='messages'\n\
             [[profile.model]]\nid='m'\nforced_tool=true\ncontext_window=1000\ncache_min_prefix=512\n\
             cache_breakpoints=2\nprice_in=1.0\nprice_in_cached=0.1\nprice_in_cache_write=1.5\nprice_out=4.0\n\
             [roles]\nchat={profile='p', model='m'}\n",
        )
        .unwrap();
        let r = ChatRole::resolve(&e).unwrap();
        assert_eq!(r.prices().unwrap().cached_input, 0.1);
        assert_eq!(r.cache_write_ratio(), Some(1.5));
        assert!(r.per_request());
        assert!(!ChatRole::resolve_host(&e).unwrap().per_request());
        let mut overrides = e.clone();
        let m = &mut overrides.profiles[0].models[0];
        m.host_billing = Some(api::endpoints::Billing::Request);
        m.chat_billing = Some(api::endpoints::Billing::Token);
        let overrides = Endpoints::from_toml(&overrides.to_toml().unwrap()).unwrap();
        assert!(ChatRole::resolve_host(&overrides).unwrap().per_request());
        assert!(!ChatRole::resolve(&overrides).unwrap().per_request());
        let unlisted = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='http://localhost'\nwire_api='chat'\n[roles]\nchat={profile='p', model='typed'}\n",
        )
        .unwrap();
        let r = ChatRole::resolve(&unlisted).unwrap();
        assert_eq!(r.model.id, "typed");
        assert_eq!(r.cache_write_ratio(), None);
        assert!(matches!(
            ChatRole::resolve(&Endpoints::default()),
            Err(Error::NoEndpoint)
        ));
        let with_host = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='http://localhost'\nwire_api='chat'\n[roles]\n\
             chat={profile='p', model='c'}\nhost={profile='p', model='h', reasoning='low'}\n",
        )
        .unwrap();
        let h = ChatRole::resolve_host(&with_host).unwrap();
        assert_eq!(
            (h.model.id.as_str(), h.reasoning.as_deref()),
            ("h", Some("low"))
        );
        assert_eq!(ChatRole::resolve(&with_host).unwrap().model.id, "c");
        assert_eq!(ChatRole::resolve_host(&unlisted).unwrap().model.id, "typed");
    }
}
