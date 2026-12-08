//! Federated Credential Management mediation.
//!
//! Spec: `FedCM`, `navigator.credentials.get` identity mediation. The relying
//! party receives an identity assertion only after mediation allows it. The
//! account list stays with the embedder chooser. Silent mediation returns a
//! token only when exactly one prior grant exists, and it never accepts a
//! fresh account choice. `preventSilentAccess` drops that relying party's
//! grants. A config URL must be `https` or `http://localhost`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Why an identity request did not return a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FedCmError {
    /// The config URL or relying-party origin is not allowed.
    InvalidUrl,
    /// `clientId`, `nonce`, or the account id is empty.
    InvalidRequest,
    /// No identity provider is registered at that config URL.
    UnknownProvider,
    /// Mediation did not allow a credential.
    NotAllowed,
}

impl fmt::Display for FedCmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidUrl => "fedcm config url or origin is not allowed",
            Self::InvalidRequest => "fedcm request is missing client id, nonce, or account id",
            Self::UnknownProvider => "fedcm identity provider is not registered",
            Self::NotAllowed => "fedcm mediation did not allow a credential",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for FedCmError {}

/// `IdentityCredentialRequestOptions.mediation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mediation {
    /// The chooser must confirm an account.
    Required,
    /// A single returning grant may skip the chooser.
    Optional,
    /// No chooser. Only an existing unambiguous grant can succeed.
    Silent,
}

/// The embedder's account chooser result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountChoice {
    /// The user dismissed the dialog.
    Dismiss,
    /// The user selected this identity-provider account id.
    Select(String),
}

/// An account the identity provider can offer. The relying party does not receive this list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAccount {
    /// `IdP` account id.
    pub id: String,
    /// Display name shown in the embedder chooser.
    pub name: String,
    /// Email shown in the embedder chooser.
    pub email: String,
}

/// One account row for the embedder chooser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountChooserRow {
    /// `IdP` account id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Email.
    pub email: String,
}

/// Credential returned to the relying party.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityCredential {
    /// Assertion minted for the selected account, client, nonce, and origin.
    pub token: String,
    /// Identity provider config URL.
    pub config_url: String,
    /// True when mediation reused a prior grant without a new choice.
    pub is_auto_selected: bool,
}

/// Registered identity provider and the grants relying parties already hold.
#[derive(Debug, Default)]
pub struct FedCm {
    providers: BTreeMap<String, Vec<ProviderAccount>>,
    grants: BTreeSet<(String, String, String)>,
}

/// Relying-party identity request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityRequest {
    /// Relying-party origin.
    pub origin: String,
    /// Identity provider config URL.
    pub config_url: String,
    /// OAuth client id.
    pub client_id: String,
    /// Nonce bound into the assertion.
    pub nonce: String,
    /// Mediation mode.
    pub mediation: Mediation,
}

impl FedCm {
    /// Empty mediator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the accounts the embedder may show for `config_url`.
    ///
    /// # Errors
    /// Returns [`FedCmError::InvalidUrl`] when `config_url` is not `https` or
    /// `http://localhost`, or [`FedCmError::InvalidRequest`] when an account id is empty.
    pub fn register_provider(
        &mut self,
        config_url: &str,
        accounts: Vec<ProviderAccount>,
    ) -> Result<(), FedCmError> {
        if !allowed_url(config_url) {
            return Err(FedCmError::InvalidUrl);
        }
        if accounts.iter().any(|account| account.id.is_empty()) {
            return Err(FedCmError::InvalidRequest);
        }
        self.providers.insert(config_url.to_owned(), accounts);
        Ok(())
    }

    /// Account rows for the embedder chooser. This is not a relying-party API.
    ///
    /// # Errors
    /// Returns [`FedCmError::UnknownProvider`] when `config_url` is not registered.
    pub fn chooser_rows(&self, config_url: &str) -> Result<Vec<AccountChooserRow>, FedCmError> {
        let accounts = self
            .providers
            .get(config_url)
            .ok_or(FedCmError::UnknownProvider)?;
        Ok(accounts
            .iter()
            .map(|account| AccountChooserRow {
                id: account.id.clone(),
                name: account.name.clone(),
                email: account.email.clone(),
            })
            .collect())
    }

    /// Runs identity mediation for `request`.
    ///
    /// # Errors
    /// Returns [`FedCmError::NotAllowed`] when mediation refuses a credential.
    /// No grant is stored in that case.
    pub fn get(
        &mut self,
        request: &IdentityRequest,
        choice: &AccountChoice,
    ) -> Result<IdentityCredential, FedCmError> {
        self.validate(request)?;
        let account_id = self.mediated_account(request, choice)?;
        let token = assertion(request, &account_id);
        self.grants.insert((
            request.origin.clone(),
            request.config_url.clone(),
            account_id,
        ));
        Ok(IdentityCredential {
            token,
            config_url: request.config_url.clone(),
            is_auto_selected: matches!(choice, &AccountChoice::Dismiss)
                || matches!(request.mediation, Mediation::Silent),
        })
    }

    /// Drops every silent-access grant for `origin`.
    pub fn prevent_silent_access(&mut self, origin: &str) {
        self.grants.retain(|(granted, _, _)| granted != origin);
    }

    /// Drops one account grant.
    ///
    /// # Errors
    /// Returns [`FedCmError::NotAllowed`] when that grant does not exist.
    pub fn disconnect(
        &mut self,
        origin: &str,
        config_url: &str,
        account_id: &str,
    ) -> Result<(), FedCmError> {
        let key = (
            origin.to_owned(),
            config_url.to_owned(),
            account_id.to_owned(),
        );
        if self.grants.remove(&key) {
            Ok(())
        } else {
            Err(FedCmError::NotAllowed)
        }
    }

    fn validate(&self, request: &IdentityRequest) -> Result<(), FedCmError> {
        if !allowed_url(&request.origin) || !allowed_url(&request.config_url) {
            return Err(FedCmError::InvalidUrl);
        }
        if request.client_id.is_empty() || request.nonce.is_empty() {
            return Err(FedCmError::InvalidRequest);
        }
        if !self.providers.contains_key(&request.config_url) {
            return Err(FedCmError::UnknownProvider);
        }
        Ok(())
    }

    fn mediated_account(
        &self,
        request: &IdentityRequest,
        choice: &AccountChoice,
    ) -> Result<String, FedCmError> {
        match request.mediation {
            Mediation::Silent => self.sole_grant(request),
            Mediation::Required => self.chosen_account(request, choice),
            Mediation::Optional => match choice {
                AccountChoice::Select(_) => self.chosen_account(request, choice),
                AccountChoice::Dismiss => self.sole_grant(request),
            },
        }
    }

    fn sole_grant(&self, request: &IdentityRequest) -> Result<String, FedCmError> {
        let mut matched = self
            .grants
            .iter()
            .filter(|(origin, config, _)| {
                origin == &request.origin && config == &request.config_url
            })
            .map(|(_, _, account)| account.clone());
        let Some(account) = matched.next() else {
            return Err(FedCmError::NotAllowed);
        };
        if matched.next().is_some() {
            return Err(FedCmError::NotAllowed);
        }
        Ok(account)
    }

    fn chosen_account(
        &self,
        request: &IdentityRequest,
        choice: &AccountChoice,
    ) -> Result<String, FedCmError> {
        let AccountChoice::Select(account_id) = choice else {
            return Err(FedCmError::NotAllowed);
        };
        if account_id.is_empty() {
            return Err(FedCmError::InvalidRequest);
        }
        let known = self
            .providers
            .get(&request.config_url)
            .is_some_and(|accounts| accounts.iter().any(|account| account.id == *account_id));
        if known {
            Ok(account_id.clone())
        } else {
            Err(FedCmError::NotAllowed)
        }
    }
}

fn assertion(request: &IdentityRequest, account_id: &str) -> String {
    format!(
        "id-assertion.{account_id}.{}.{}.{}.{}",
        request.client_id, request.nonce, request.origin, request.config_url
    )
}

fn allowed_url(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("https://") {
        return host_is_present(rest);
    }
    let Some(rest) = value.strip_prefix("http://localhost") else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#') {
        return true;
    }
    let Some(after_colon) = rest.strip_prefix(':') else {
        return false;
    };
    match after_colon.split(['/', '?', '#']).next() {
        Some(port) => !port.is_empty() && port.chars().all(|character| character.is_ascii_digit()),
        None => false,
    }
}

fn host_is_present(rest: &str) -> bool {
    match rest.split(['/', '?', '#']).next() {
        Some(host) => !host.is_empty(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{AccountChoice, FedCm, FedCmError, IdentityRequest, Mediation, ProviderAccount};

    fn account(id: &str) -> ProviderAccount {
        ProviderAccount {
            id: id.to_owned(),
            name: format!("Name {id}"),
            email: format!("{id}@idp.test"),
        }
    }

    fn request(mediation: Mediation) -> IdentityRequest {
        IdentityRequest {
            origin: "https://shop.test".to_owned(),
            config_url: "https://idp.test/config".to_owned(),
            client_id: "client".to_owned(),
            nonce: "n-1".to_owned(),
            mediation,
        }
    }

    #[test]
    fn required_mediation_hides_accounts_until_the_user_selects_one() -> Result<(), FedCmError> {
        let mut fedcm = FedCm::new();
        fedcm.register_provider(
            "https://idp.test/config",
            vec![account("ada"), account("bea")],
        )?;
        assert!(
            fedcm
                .register_provider("http://idp.test/config", vec![])
                .is_err()
        );
        let rows = fedcm.chooser_rows("https://idp.test/config")?;
        assert_eq!(rows.len(), 2);
        let dismissed = fedcm.get(&request(Mediation::Required), &AccountChoice::Dismiss);
        assert_eq!(dismissed, Err(FedCmError::NotAllowed));
        let silent = fedcm.get(&request(Mediation::Silent), &AccountChoice::Dismiss);
        assert_eq!(silent, Err(FedCmError::NotAllowed));
        let credential = fedcm.get(
            &request(Mediation::Required),
            &AccountChoice::Select("ada".to_owned()),
        )?;
        assert!(!credential.is_auto_selected);
        assert_eq!(
            credential.token,
            "id-assertion.ada.client.n-1.https://shop.test.https://idp.test/config"
        );
        assert!(
            fedcm
                .get(
                    &request(Mediation::Required),
                    &AccountChoice::Select("cy".to_owned()),
                )
                .is_err()
        );
        let auto = fedcm.get(
            &request(Mediation::Silent),
            &AccountChoice::Select("bea".to_owned()),
        )?;
        assert!(auto.is_auto_selected);
        assert!(auto.token.contains(".ada."));
        assert!(!auto.token.contains(".bea."));
        fedcm.prevent_silent_access("https://shop.test");
        assert_eq!(
            fedcm.get(&request(Mediation::Silent), &AccountChoice::Dismiss),
            Err(FedCmError::NotAllowed)
        );
        Ok(())
    }

    #[test]
    fn two_grants_are_not_auto_selected() -> Result<(), FedCmError> {
        let mut fedcm = FedCm::new();
        fedcm.register_provider(
            "https://idp.test/config",
            vec![account("ada"), account("bea")],
        )?;
        fedcm.get(
            &request(Mediation::Required),
            &AccountChoice::Select("ada".to_owned()),
        )?;
        fedcm.get(
            &request(Mediation::Required),
            &AccountChoice::Select("bea".to_owned()),
        )?;
        assert_eq!(
            fedcm.get(&request(Mediation::Optional), &AccountChoice::Dismiss),
            Err(FedCmError::NotAllowed)
        );
        fedcm.disconnect("https://shop.test", "https://idp.test/config", "bea")?;
        let credential = fedcm.get(&request(Mediation::Optional), &AccountChoice::Dismiss)?;
        assert!(credential.is_auto_selected);
        assert!(credential.token.contains(".ada."));
        assert!(
            fedcm
                .disconnect("https://shop.test", "https://idp.test/config", "bea")
                .is_err()
        );
        Ok(())
    }
}
