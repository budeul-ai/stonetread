//! deskhand: a small team help desk on the agent platform framework. People write in
//! threads; two agents (`support` and `ops`) work in them.

pub mod agents;
pub mod model;
pub mod observers;
pub mod server;
pub mod shop;
pub mod tools;

use stonetread::prelude::*;

/// Everything of the help desk a `Runtime` needs besides the store, the model provider and
/// the timings: the resolver, the observers, the tools' data, the app's gate and who may
/// answer. The server and the tests both build on this.
pub fn desk_builder(
    shop: shop::Shop,
    config: agents::DeskConfig,
    worker: &str,
) -> stonetread::RuntimeBuilder {
    let gate_shop = shop.clone();
    let answer_shop = shop.clone();
    Runtime::builder()
        .agent_resolver(agents::Desk {
            shop: shop.clone(),
            config,
        })
        .observer("feed", observers::Feed { shop: shop.clone() })
        .observer("audit", observers::Audit { shop: shop.clone() })
        .observer("handoff", observers::Handoff { shop: shop.clone() })
        .data(tools::ShopReader(shop))
        .data(tools::WorkerName(worker.to_owned()))
        .gate(move |call, cx| observers::app_gate(gate_shop.clone(), call, cx))
        .may_answer(move |q, ans, by| observers::may_answer(answer_shop.clone(), q, ans, by))
}
