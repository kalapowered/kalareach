// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The account requests to our server. It is not trusted with more than saying who is there:
//! everything that lets a device in is signed by a phone and checked by the device that gets it.

use super::when;
use crate::endpoint::api;
use crate::{Intro, IntroError};
use iroh::{Endpoint, SecretKey};
use kr_wire::{Grant, Millis, Removal};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What a device keeps while it is signed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIn {
    pub account: String,
    pub email: String,
    pub token: String,
}

/// The account as our server tells it.
/// A phone that can get into a computer, as that computer tells the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanGetIn {
    pub phone: String,
    pub name: String,
    pub pairing: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    pub account: String,
    pub email: String,
    #[serde(default)]
    pub devices: Vec<Listed>,
    /// Newest first.
    #[serde(default)]
    pub grants: Vec<Grant>,
    #[serde(default)]
    pub removals: Vec<Removal>,
}

/// What a computer is told when it says who it lets in.
pub enum Answer {
    On(Listing),
    /// It was taken off the account. With the word come the removals that our server still has
    /// for it.
    TakenOff(Vec<Removal>),
}

/// A computer or phone of the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub key: String,
    /// "phone" or "machine".
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub added: Millis,
    /// Who can get into a computer. Nothing for a phone, and for a computer that doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phones: Option<Vec<CanGetIn>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AccountError {
    /// The code from the mail isn't that one.
    WrongCode,
    /// The code expired or was tried too often. A new one is needed.
    CodeGone,
    /// A limit of ours, and the moment at which it goes on, in seconds since 1970.
    TooMany(Option<u64>),
    /// Everybody's sign-in mails for the day are gone, whoever asks.
    MailsUsedUp,
    /// This device is no longer on the account.
    SignedOut,
    /// The account has all the devices that it can have.
    Full,
    /// The address doesn't look like one.
    Refused,
    /// The right code came, and this computer couldn't write the sign-in down.
    NotSaved,
    /// The mail with the code couldn't be sent, so the address may be wrong.
    NoMail,
    Unreachable,
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let AccountError::TooMany(Some(then)) = self {
            return write!(
                out,
                "KalaReach got too many requests. Try again {}.",
                when::words(*then)
            );
        }
        out.write_str(match self {
            AccountError::WrongCode => "That isn't the code. Try again.",
            AccountError::CodeGone => "That code no longer works. Start again.",
            AccountError::TooMany(_) => "KalaReach got too many requests. Try again later.",
            AccountError::MailsUsedUp => {
                "Sign-in mails are used up for today. Pairing with a code still works."
            }
            AccountError::SignedOut => "This device is signed out.",
            AccountError::Full => "This account is full.",
            AccountError::Refused => "That didn't work. Check what you typed.",
            AccountError::NotSaved => "Couldn't save the sign-in. Try again.",
            AccountError::NoMail => {
                "We couldn't email a code to that address. Check it, or try again later."
            }
            AccountError::Unreachable => "Can't reach KalaReach. Check your internet connection.",
        })
    }
}

impl std::error::Error for AccountError {}

impl From<IntroError> for AccountError {
    fn from(_: IntroError) -> Self {
        AccountError::Unreachable
    }
}

pub struct Accounts {
    server: Intro,
    api: String,
}

impl Accounts {
    /// Uses the trust anchors of the endpoint.
    pub fn new(endpoint: &Endpoint) -> Accounts {
        Accounts { server: Intro::new(endpoint), api: api() }
    }

    /// Mails a code to the address. Only this key can use it.
    pub async fn send_code(&self, key: &SecretKey, email: &str) -> Result<(), AccountError> {
        let body = json!({"email": email});
        let (status, answer) = self.raw(Method::POST, key, "/signin", None, body.clone()).await?;
        match status {
            _ if status.is_success() => Ok(()),
            // Our server says this when the mail didn't go out.
            StatusCode::SERVICE_UNAVAILABLE => Err(AccountError::NoMail),
            _ => Err(refusal(status, &answer)),
        }
    }

    /// `alone` signs every other device out of the account. It is how somebody gets back into a
    /// full one, after `Full`: the same code is still good.
    pub async fn sign_in(
        &self,
        key: &SecretKey,
        email: &str,
        code: &str,
        kind: &str,
        name: &str,
        alone: bool,
    ) -> Result<SignedIn, AccountError> {
        let mut body = json!({"email": email, "code": code, "kind": kind, "name": name});
        if alone {
            body["signout"] = true.into();
        }
        self.ask(Method::POST, key, "/signin/code", None, body).await
    }

    /// What is on the account. `name` renames this device.
    pub async fn list(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
        name: &str,
    ) -> Result<Listing, AccountError> {
        self.ask(Method::POST, key, "/account", Some(signed), json!({"name": name})).await
    }

    /// `list` for a computer, which says who it lets in. If it was taken off, the same answer says
    /// what was removed there: asking again for that could fail.
    pub async fn report(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
        name: &str,
        phones: &[CanGetIn],
    ) -> Result<Answer, AccountError> {
        #[derive(Default, Deserialize)]
        struct Parting {
            #[serde(default)]
            removals: Vec<Removal>,
        }
        let body = json!({"name": name, "phones": phones});
        let (status, answer) = self.raw(Method::POST, key, "/account", Some(signed), body).await?;
        if status.is_success() {
            let listing = serde_json::from_slice(&answer).map_err(|_| AccountError::Unreachable)?;
            return Ok(Answer::On(listing));
        }
        match refusal(status, &answer) {
            AccountError::SignedOut => {
                let parting = serde_json::from_slice::<Parting>(&answer).unwrap_or_default();
                Ok(Answer::TakenOff(parting.removals))
            }
            error => Err(error),
        }
    }

    /// Replaces every grant that this phone left there before.
    pub async fn put_grants(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
        grants: &[Grant],
    ) -> Result<(), AccountError> {
        let body = json!({"grants": grants});
        self.done(Method::PUT, key, "/account/grants", Some(signed), body).await
    }

    /// Takes a device off the account.
    pub async fn remove(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
        removal: &Removal,
    ) -> Result<(), AccountError> {
        let body = json!({"removal": removal});
        self.done(Method::POST, key, "/account/remove", Some(signed), body).await
    }

    /// Signs this device out.
    pub async fn leave(&self, key: &SecretKey, signed: &SignedIn) -> Result<(), AccountError> {
        self.done(Method::DELETE, key, "/account/device", Some(signed), json!({})).await
    }

    /// Signs every device out of the account, this one too. Each signs in again with a new code
    /// by mail.
    pub async fn sign_out_all(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
    ) -> Result<(), AccountError> {
        self.done(Method::POST, key, "/account/signout", Some(signed), json!({})).await
    }

    /// Deletes the account and everything that our server has of it.
    pub async fn delete(&self, key: &SecretKey, signed: &SignedIn) -> Result<(), AccountError> {
        self.done(Method::DELETE, key, "/account", Some(signed), json!({})).await
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        method: Method,
        key: &SecretKey,
        path: &str,
        signed: Option<&SignedIn>,
        body: Value,
    ) -> Result<T, AccountError> {
        let answer = self.request(method, key, path, signed, body).await?;
        serde_json::from_slice(&answer).map_err(|_| AccountError::Unreachable)
    }

    async fn done(
        &self,
        method: Method,
        key: &SecretKey,
        path: &str,
        signed: Option<&SignedIn>,
        body: Value,
    ) -> Result<(), AccountError> {
        self.request(method, key, path, signed, body).await.map(|_| ())
    }

    async fn raw(
        &self,
        method: Method,
        key: &SecretKey,
        path: &str,
        signed: Option<&SignedIn>,
        mut body: Value,
    ) -> Result<(StatusCode, Vec<u8>), AccountError> {
        body["key"] = key.public().to_string().into();
        let body = body.to_string();
        let url = format!("{}{path}", self.api);
        let token = signed.map(|signed| signed.token.as_str());
        Ok(self.server.signed(method, key, &url, token, |_| body.clone()).await?)
    }

    async fn request(
        &self,
        method: Method,
        key: &SecretKey,
        path: &str,
        signed: Option<&SignedIn>,
        body: Value,
    ) -> Result<Vec<u8>, AccountError> {
        let (status, answer) = self.raw(method, key, path, signed, body).await?;
        if status.is_success() {
            return Ok(answer);
        }
        Err(refusal(status, &answer))
    }
}

fn refusal(status: StatusCode, answer: &[u8]) -> AccountError {
    let word = serde_json::from_slice::<Value>(answer).unwrap_or_default();
    match word["error"].as_str() {
        Some("wrong_code") => AccountError::WrongCode,
        Some("code_gone") => AccountError::CodeGone,
        Some("signed_out") => AccountError::SignedOut,
        Some("full") => AccountError::Full,
        Some("mails_used_up") => AccountError::MailsUsedUp,
        _ if status == StatusCode::TOO_MANY_REQUESTS => {
            // No limit of ours is longer than a day.
            let wait = word["retry"].as_u64().map(|wait| wait.min(86_400));
            AccountError::TooMany(wait.map(|wait| when::now() + wait))
        }
        _ if status == StatusCode::BAD_REQUEST => AccountError::Refused,
        _ => AccountError::Unreachable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_when_a_limit_goes_on() {
        let said = refusal(StatusCode::TOO_MANY_REQUESTS, br#"{"error":"too_many","retry":90}"#);
        let text = said.to_string();
        let time = text.strip_suffix('.').and_then(|text| text.rsplit_once("at ")).expect(&text).1;
        assert!(time.len() == 5 && time.as_bytes()[2] == b':', "{text}");
        let without = refusal(StatusCode::TOO_MANY_REQUESTS, b"{}");
        assert_eq!(without.to_string(), "KalaReach got too many requests. Try again later.");
        // Nobody can get a mail then, so it has words of its own.
        let used_up =
            refusal(StatusCode::TOO_MANY_REQUESTS, br#"{"error":"mails_used_up","retry":90}"#);
        assert_eq!(used_up, AccountError::MailsUsedUp);
    }
}
