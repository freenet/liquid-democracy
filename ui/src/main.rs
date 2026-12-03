//! Web UI for the liquid-democracy dApp on Freenet.
//!
//! `layout` (the delegation picture) and `explain` (the sentences) are pure and
//! tested natively; `api` and `app` need a browser.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[cfg(target_arch = "wasm32")]
mod api;
#[cfg(target_arch = "wasm32")]
mod app;
mod explain;
mod layout;

#[cfg(target_arch = "wasm32")]
fn main() {
    dioxus::launch(app::app);
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!(
        "ld-ui is a browser app: build it with `dx build` (see scripts/publish-ui-local.sh)."
    );
}
