//! `routectl test <target> [--prompt ...]` -- one-shot completion against
//! a configured alias or `[models.X]` nickname.

use std::collections::HashSet;
use std::sync::Arc;

use routectl_core::{ChatRequest, Error, Message, Result, Role, schema::MessageContent};
use routectl_router::{
    BuildOptions, Config, Router, alias_steps, build_resolved_models, collect_config_validation,
    resolve_alias_value,
};

use crate::server::CompositeStore;

pub async fn run(config: Config, target: &str, prompt: &str) -> Result<()> {
    // Same composite resolver as `serve`: oauth:// goes to OAuthStore,
    // env/file/literal to MemoryStore. Lets `routectl test` exercise
    // the same secret-resolution path the server uses.
    run_with(
        config,
        CompositeStore::open_default().await?,
        target,
        prompt,
    )
    .await
}

/// [`run`] over an already-open store.
async fn run_with(config: Config, store: CompositeStore, target: &str, prompt: &str) -> Result<()> {
    let config = Arc::new(config);
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(store.clone());
    let mut router = Router::new(config.clone());

    // Run the shared startup-validation suite before building providers,
    // fail-fast on the first error so `routectl test` against a
    // misconfigured alias / retry / bedrock / credential-source block
    // surfaces the same precise error the serve path produces, instead of
    // an opaque failure at dispatch time. The collected strings are bare;
    // wrapping in `Error::Config` re-adds the `config: ` prefix on render.
    let validation = collect_config_validation(&config);
    if let Some(first) = validation.errors.into_iter().next() {
        return Err(Error::Config(first));
    }

    // Same BuildOptions path as `serve` so a `routectl test` run
    // exercises exactly the production translation contract.
    let opts = BuildOptions::new().with_normalize_tools(config.cache.normalize_tools);

    // Failures only become fatal when no model of the target's chain
    // could be built.
    let (resolved_models, failed) = build_resolved_models(&config, secrets, opts).await?;
    router.install_resolved_models(resolved_models);
    report_unbuilt_chain_models(&config, target, &failed)?;

    let req = ChatRequest {
        model: target.to_string(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text(prompt.to_string()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(512),
        stream: Some(false),
        ..Default::default()
    };

    let answer = router.complete(req).await;
    let saved = store.finish_renewals().await;
    let mut resp = answer?;
    crate::ingress::join_text_kept_apart(&mut resp);
    print_response(&resp);
    saved
}

/// Name on stderr the models of `target`'s chain that could not be built, so
/// that stdout holds the answer alone. Runs before the request, so the names
/// show even when no other model answers.
///
/// # Errors
/// `Error::Config` naming them when the chain has no other model. Dispatch
/// would fall through to a nickname or `default` there, and the answer would
/// hide that the target itself is broken.
fn report_unbuilt_chain_models(
    config: &Config,
    target: &str,
    failed: &[(String, String)],
) -> Result<()> {
    let Some(value) = resolve_alias_value(config, target) else {
        return Ok(());
    };
    let chain: HashSet<String> = alias_steps(config, &value)?
        .into_iter()
        .flat_map(|step| step.models)
        .collect();
    let unbuilt: Vec<String> = failed
        .iter()
        .filter(|(model, _)| chain.contains(model))
        .map(|(model, reason)| format!("  - {model}: {reason}"))
        .collect();
    if unbuilt.is_empty() {
        return Ok(());
    }
    let detail = unbuilt.join("\n");
    if unbuilt.len() == chain.len() {
        return Err(Error::Config(format!(
            "target `{target}` references model(s) that failed to build:\n{detail}"
        )));
    }
    eprintln!("note: target `{target}` skips model(s) that failed to build:\n{detail}");
    Ok(())
}

fn print_response(resp: &routectl_core::ChatResponse) {
    if let Some(provider) = resp.routectl_provider.as_deref() {
        println!("[provider: {provider}, model: {}]", resp.model);
    }
    let Some(choice) = resp.choices.first() else {
        println!("(no choices in response)");
        return;
    };

    if !choice.message.reasoning_details.is_empty() {
        println!("--- reasoning ---");
        for detail in &choice.message.reasoning_details {
            if let Some(text) = detail.payload.get("text").and_then(|v| v.as_str()) {
                println!("{text}");
            } else if let Some(summary) = detail.payload.get("summary").and_then(|v| v.as_str()) {
                println!("[summary] {summary}");
            } else {
                println!(
                    "[{}] (encrypted/redacted)",
                    detail.format.as_deref().unwrap_or("unknown")
                );
            }
        }
        println!("--- response ---");
    } else if let Some(reasoning) = choice.message.reasoning.as_deref() {
        println!("--- reasoning ---\n{reasoning}\n--- response ---");
    }

    print_answer(&choice.message);

    if let Some(usage) = &resp.usage {
        let reasoning_part = usage
            .reasoning_tokens
            .map(|n| format!(", reasoning: {n}"))
            .unwrap_or_default();
        println!(
            "\n[tokens: prompt {} + completion {} = total {}{reasoning_part}]",
            usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
        );
    }
}

/// Print the message's content, then its refusal on a marked line of its own
/// so that it does not read as an ordinary answer.
fn print_answer(message: &Message) {
    let refusal = message.refusal.as_deref().filter(|text| !text.is_empty());
    match &message.content {
        MessageContent::Text(t) => println!("{t}"),
        MessageContent::Null if refusal.is_some() => {}
        MessageContent::Null => println!("(no content)"),
        MessageContent::Parts(p) => {
            for part in p {
                // Display the JSON wire form. Typed ContentPart variants
                // (text, image, tool_use, ...) serialize to the original
                // Anthropic-shape body verbatim.
                match serde_json::to_string(part) {
                    Ok(s) => println!("{s}"),
                    Err(_) => println!("{part:?}"),
                }
            }
        }
    }
    if let Some(refusal) = refusal {
        println!("[refusal] {refusal}");
    }
}

#[cfg(test)]
#[path = "test_unsaved_login_tests.rs"]
mod unsaved_login_tests;
