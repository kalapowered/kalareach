// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The account requests to our server. It is not trusted with more than saying who is there:
//! everything that lets a device in is signed by a phone and checked by the device that gets it.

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

/// A computer or phone of the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub key: String,
    /// "phone" or "machine".
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub added: Millis,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AccountError {
    /// The code from the mail isn't that one.
    WrongCode,
    /// The code expired or was tried too often. A new one is needed.
    CodeGone,
    TooMany,
    /// This device is no longer on the account.
    SignedOut,
    /// The account has all the devices that it can have.
    Full,
    /// The address doesn't look like one.
    Refused,
    Unreachable,
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            AccountError::WrongCode => "That isn't the code. Try again.",
            AccountError::CodeGone => "That code has expired. Ask for a new one.",
            AccountError::TooMany => "That was too often. Try again later.",
            AccountError::SignedOut => "This device is signed out.",
            AccountError::Full => "This account has too many devices. Remove one first.",
            AccountError::Refused => "That didn't work. Check what you typed.",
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
        self.done(Method::POST, key, "/signin", None, body).await
    }

    pub async fn sign_in(
        &self,
        key: &SecretKey,
        email: &str,
        code: &str,
        kind: &str,
        name: &str,
    ) -> Result<SignedIn, AccountError> {
        let body = json!({"email": email, "code": code, "kind": kind, "name": name});
        self.ask(Method::POST, key, "/signin/code", None, body).await
    }

    /// What is on the account. `name` renames this device.
    pub async fn list(
        &self,
        key: &SecretKey,
        signed: &SignedIn,
        name: &str,
    ) -> Result<Listing, AccountError> {
        let body = json!({"name": name});
        self.ask(Method::POST, key, "/account", Some(signed), body).await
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

    async fn request(
        &self,
        method: Method,
        key: &SecretKey,
        path: &str,
        signed: Option<&SignedIn>,
        mut body: Value,
    ) -> Result<Vec<u8>, AccountError> {
        body["key"] = key.public().to_string().into();
        let body = body.to_string();
        let url = format!("{}{path}", self.api);
        let token = signed.map(|signed| signed.token.as_str());
        let (status, answer) =
            self.server.signed(method, key, &url, token, |_| body.clone()).await?;
        if status.is_success() {
            return Ok(answer);
        }
        let word = serde_json::from_slice::<Value>(&answer).unwrap_or_default();
        Err(match word["error"].as_str() {
            Some("wrong_code") => AccountError::WrongCode,
            Some("code_gone") => AccountError::CodeGone,
            Some("signed_out") => AccountError::SignedOut,
            Some("full") => AccountError::Full,
            _ if status == StatusCode::TOO_MANY_REQUESTS => AccountError::TooMany,
            _ if status == StatusCode::BAD_REQUEST => AccountError::Refused,
            _ => AccountError::Unreachable,
        })
    }
}
