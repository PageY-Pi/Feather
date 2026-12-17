//! Read-only: why does compaction keep firing on a real session?
//!
//! Prints the numbers `compact` decides on — trigger, room, both candidate cuts,
//! and what each would leave in context — for the session it is pointed at.
//!
//! Run: cargo run -p feather --example compaction_diag -- <session-dir>

use feather_core::compaction::{self, CompactionSettings};
use feather_core::message::Message;
use feather_core::session::Session;
use feather_core::tokenizer;
use std::path::PathBuf;

fn main() -> anyhow::Result<()> {
    let dir: PathBuf = std::env::args()
        .nth(1)
        .expect("usage: compaction_diag <session-dir>")
        .into();
    let home = dir
        .parent()
        .and_then(|p| p.parent())
        .expect("session dir has no home")
        .to_path_buf();
    let session = Session::open(&dir, &home)?;
    let messages: Vec<Message> = session.messages().to_vec();

    // The settings that produced the reported numbers.
    let settings = CompactionSettings {
        enabled: true,
        reserve_tokens: 16_384,
        keep_recent_tokens: 20_000,
        ..CompactionSettings::default()
    };
    let context_window = 272_000u64;
    let trigger = context_window.saturating_sub(settings.reserve_tokens);

    let context_tokens = session.context_tokens();
    let without_thinking = session.context_tokens_without_thinking();
    println!("messages            {}", messages.len());
    println!("context_tokens      {context_tokens}");
    println!("without_thinking    {without_thinking}");
    println!("trigger             {trigger}");
    println!();

    // Where the instructions are: rewind/compaction boundaries depend on them.
    let instructions: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.role == feather_core::message::Role::User
                && m.tool_call_id.is_none()
                && !compaction::is_compaction_summary(&m.text_cow())
        })
        .map(|(i, _)| i)
        .collect();
    println!(
        "user instructions at {:?}",
        &instructions[..instructions.len().min(20)]
    );

    let protected = compaction::plan_cut_without_thinking(&messages, settings.keep_recent_tokens);
    let budget = compaction::plan_cut_budget(&messages, settings.keep_recent_tokens);

    // Reproduce `compaction_cut`'s own choice: it prefers the protected span when
    // that span is affordable and protects real work.
    let mut provisional = messages[protected..].to_vec();
    compaction::shrink_kept_span(&mut provisional, &settings);
    let protected_kept: u64 = provisional
        .iter()
        .map(tokenizer::estimate_message_tokens_without_thinking)
        .sum();
    let protects_work = messages[protected..]
        .iter()
        .any(|m| m.role != feather_core::message::Role::User || m.text_cow().len() > 200);
    let message_tokens: u64 = messages
        .iter()
        .map(tokenizer::estimate_message_tokens)
        .sum();
    let static_tokens = context_tokens.saturating_sub(message_tokens);
    let room = compaction::compaction_room(trigger, static_tokens, &settings);
    println!();
    println!("static (system+tools) ~{static_tokens}");
    println!("room                  {room}");
    println!(
        "protected_kept        {protected_kept}  affordable={}",
        protected_kept <= room
    );
    println!("protects_work         {protects_work}");
    let within_budget = protected_kept <= settings.keep_recent_tokens.saturating_mul(3);
    println!(
        "compaction_cut picks  {}",
        if protected > 0 && protects_work && protected_kept <= room && within_budget {
            "protected"
        } else {
            "budget"
        }
    );
    // Mirror `Agent::compact`'s own choice between moving the cut and carrying the
    // instruction as a separate message.
    let decided = if protected > 0 && protects_work && protected_kept <= room && within_budget {
        protected
    } else {
        budget
    };
    let rescued =
        compaction::protect_opening_instruction(&messages, decided, settings.keep_recent_tokens);
    let rescue_cost: u64 = messages[rescued..decided]
        .iter()
        .map(tokenizer::estimate_message_tokens_without_thinking)
        .sum();
    let carry = rescued < decided && rescue_cost > settings.keep_recent_tokens / 2;
    let cut = if carry { decided } else { rescued };
    println!();
    println!(
        "compact uses cut={cut} (rescue to {rescued} cost {rescue_cost}, carry_instruction={carry})"
    );
    let protected_after = cut;
    let budget_after = cut;
    println!();
    println!("plan_cut_without_thinking   {protected} -> protected {protected_after}");
    println!("plan_cut_budget             {budget} -> protected {budget_after}");

    for (label, cut) in [("protected", protected_after), ("budget", budget_after)] {
        let mut kept = compaction::without_thinking(&messages[cut..]);
        compaction::shrink_kept_span(&mut kept, &settings);
        let kept_tokens: u64 = kept
            .iter()
            .map(tokenizer::estimate_message_tokens_without_thinking)
            .sum();
        let folded = &messages[..cut];
        println!();
        println!("{label}: cut={cut}");
        println!("  summarized rows   {}", folded.len());
        println!("  kept rows         {}", kept.len());
        println!(
            "  kept tokens       {kept_tokens}  (keep budget {})",
            settings.keep_recent_tokens
        );
        // Where the kept span's budget actually goes, so a rewrite that clears the
        // threshold can be told apart from one that merely fits the window.
        let mut by_role: std::collections::BTreeMap<String, (usize, u64)> =
            std::collections::BTreeMap::new();
        for m in &kept {
            let entry = by_role.entry(format!("{:?}", m.role)).or_default();
            entry.0 += 1;
            entry.1 += tokenizer::estimate_message_tokens_without_thinking(m);
        }
        for (role, (count, tokens)) in &by_role {
            println!("    {role:<12} {count:>4} rows  {tokens:>8} tokens");
        }
    }
    Ok(())
}
