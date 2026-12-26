//! `#[job]` erases only the handler's type. Serde and Send bounds are checked by Rust.
use super::{sdk_crate, stays_outside};
use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::{Error, ItemFn, LitInt, LitStr, Visibility};

pub(crate) fn expand(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let mut body: ItemFn = syn::parse2(item)?;
    let sig = &body.sig;
    if sig.asyncness.is_none()
        || !matches!(sig.safety, syn::Safety::Default)
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || sig.receiver().is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
        || !(1..=2).contains(&sig.inputs.len())
    {
        return Err(Error::new_spanned(
            sig,
            "expected async fn([cx: JobContext,] event: E) -> JobResult",
        ));
    }
    let (mut name, mut version, mut attempts, mut timeout) = (None, None, None, None);
    syn::meta::parser(|meta| {
        if meta.path.is_ident("name") {
            let text = meta.value()?.parse::<LitStr>()?.value();
            if text.trim().is_empty() || name.replace(text).is_some() {
                return Err(meta.error("provide a non-empty job name once"));
            }
            return Ok(());
        }
        let (slot, upper) = if meta.path.is_ident("version") {
            (&mut version, u32::MAX)
        } else if meta.path.is_ident("attempts") {
            (&mut attempts, 100)
        } else if meta.path.is_ident("timeout_ms") {
            (&mut timeout, 86_400_000)
        } else {
            return Err(meta.error("expected name, version, attempts or timeout_ms"));
        };
        let value = meta.value()?.parse::<LitInt>()?.base10_parse::<u32>()?;
        if !(1..=upper).contains(&value) || slot.replace(value).is_some() {
            return Err(meta.error(format!("provide this option once, in 1..={upper}")));
        }
        Ok(())
    })
    .parse2(attr)?;
    let sdk = sdk_crate();
    let vis = body.vis.clone();
    let ident = body.sig.ident.clone();
    let name = name.unwrap_or_else(|| ident.unraw().to_string());
    let version = version.unwrap_or(1);
    let attempts = u16::try_from(attempts.unwrap_or(3))
        .map_err(|_| Error::new_spanned(&ident, "invalid attempts"))?;
    let timeout = timeout.unwrap_or(30_000);
    let (outer, inner): (Vec<_>, Vec<_>) = body.attrs.into_iter().partition(stays_outside);
    body.attrs = inner;
    body.vis = Visibility::Inherited;
    let function = if body.sig.inputs.len() == 1 {
        quote!(|_, event| #ident(event))
    } else {
        quote!(#ident)
    };
    Ok(quote! {
        #(#outer)*
        #[must_use]
        #vis fn #ident() -> ::#sdk::jobs::Job {
            #[allow(clippy::unused_async)]
            #body
            ::#sdk::jobs::Job::new(#name, #version, #attempts, #timeout, #function)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::expand;
    use quote::quote;
    #[test]
    fn rejects_invalid_jobs() {
        let valid = quote!(
            async fn work(event: Event) -> JobResult {
                Ok(())
            }
        );
        for args in [
            quote!(version = 0),
            quote!(attempts = 101),
            quote!(name = ""),
            quote!(name = "a", name = "b"),
            quote!(timeout_ms = 0),
            quote!(priority = 1),
        ] {
            assert!(expand(args, valid.clone()).is_err());
        }
        for item in [
            quote!(
                fn work(e: Event) {}
            ),
            quote!(
                async fn work() {}
            ),
            quote!(
                async fn work<T>(e: T) {}
            ),
            quote!(
                async fn work(&self, e: Event) {}
            ),
        ] {
            assert!(expand(quote!(), item).is_err());
        }
    }
}
