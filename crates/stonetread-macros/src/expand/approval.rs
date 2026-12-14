//! Parse the options shared by a tool and its group's default.
//! Only emit builder calls. Core validates and evaluates the declaration.

use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::{Error, LitStr, Token};

use super::Parameter;

pub(super) struct Approval {
    key: Option<LitStr>,
    methods: TokenStream,
}

impl Approval {
    pub(super) fn from_meta(meta: syn::Meta) -> syn::Result<Self> {
        match meta {
            syn::Meta::List(list) => Self::parse(list.tokens),
            syn::Meta::Path(_) => Self::parse(TokenStream::new()),
            syn::Meta::NameValue(_) => Err(Error::new_spanned(
                meta,
                "approval flags take no value: use approval or approval(...)",
            )),
        }
    }

    pub(super) fn parse(tokens: TokenStream) -> syn::Result<Self> {
        let sdk = super::sdk_crate();
        let mut key = None;
        let mut methods = TokenStream::new();
        let mut seen = HashSet::new();
        syn::meta::parser(|meta| {
            let option = meta
                .path
                .get_ident()
                .ok_or_else(|| meta.error("expected an approval option"))?;
            let name = option.to_string();
            if !seen.insert(name.clone()) {
                return Err(meta.error("duplicate approval option"));
            }
            methods.extend(match name.as_str() {
                "remember" if !meta.input.peek(Token![=]) => quote!(.remember_by_name()),
                "remember" => {
                    let literal: LitStr = meta.value()?.parse()?;
                    if literal.value().is_empty() {
                        return Err(meta.error("a remember key cannot be empty"));
                    }
                    key = Some(literal.clone());
                    quote!(.remember(#literal))
                }
                "message" => {
                    let literal: LitStr = meta.value()?.parse()?;
                    if literal.value().trim().is_empty() {
                        return Err(meta.error("an approval message cannot be blank"));
                    }
                    quote!(.message(#literal))
                }
                "upto" => {
                    let literal: LitStr = meta.value()?.parse()?;
                    match literal.value().as_str() {
                        "thread" => quote!(.upto(::#sdk::Remember::Thread)),
                        "always" => quote!(.upto(::#sdk::Remember::Always)),
                        _ => return Err(Error::new_spanned(literal, "expected thread or always")),
                    }
                }
                "any_requester" => quote!(.any_requester()),
                "expires_in" | "remember_expires_in" => {
                    let literal: LitStr = meta.value()?.parse()?;
                    let secs = seconds(&literal)?;
                    quote!(.#option(::std::time::Duration::from_secs(#secs)))
                }
                _ => return Err(meta.error("unknown approval option")),
            });
            Ok(())
        })
        .parse2(tokens)?;
        if !seen.contains("remember")
            && ["upto", "any_requester", "remember_expires_in"]
                .iter()
                .any(|name| seen.contains(*name))
        {
            return Err(Error::new_spanned(
                methods,
                "these approval options require remember",
            ));
        }
        Ok(Self { key, methods })
    }

    pub(super) fn policy(&self) -> TokenStream {
        let sdk = super::sdk_crate();
        let methods = &self.methods;
        quote!(::#sdk::Approval::new() #methods)
    }

    pub(super) fn tool(&self, named: Option<&[Parameter]>) -> syn::Result<TokenStream> {
        if let (Some(names), Some(key)) = (named, &self.key) {
            for rest in key.value().split('{').skip(1) {
                let (name, _) = rest
                    .split_once('}')
                    .ok_or_else(|| Error::new_spanned(key, "unclosed remember placeholder"))?;
                if !names.iter().any(|arg| arg.name.unraw() == name) {
                    return Err(Error::new_spanned(
                        key,
                        format!("remember refers to unknown argument `{name}`"),
                    ));
                }
            }
        }
        if self.methods.is_empty() {
            Ok(quote!(.approval()))
        } else {
            let policy = self.policy();
            Ok(quote!(.approval_with(#policy)))
        }
    }
}

fn seconds(literal: &LitStr) -> syn::Result<u64> {
    let error = || {
        Error::new_spanned(
            literal,
            "expected a positive duration with unit s, m, h or d",
        )
    };
    let value = literal.value();
    let scale = match value.as_bytes().last() {
        Some(b's') => 1,
        Some(b'm') => 60,
        Some(b'h') => 3600,
        Some(b'd') => 86400,
        _ => return Err(error()),
    };
    let digits = &value[..value.len() - 1];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(error());
    }
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|n| *n > 0)
        .ok_or_else(error)
}
