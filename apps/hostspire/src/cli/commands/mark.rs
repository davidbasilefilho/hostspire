//! `hostspire mark [TEXT]`: a marker in the timeline, so a change can be judged by before and after.

use serde_json::json;

use crate::cli::args::MarkArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::Output;
use crate::collect::Redactor;
use crate::collect::stability::marker;

/// What to write, as the usage error and the question say it.
const EXAMPLE: &str = "write what changed, such as `hostspire mark \"Curve Optimizer -5\"`";

/// The text of the marker on one line, which a table can hold.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text of the marker: the argument, or what the person writes when it is missing and a
/// question may be asked.
fn text_of(ctx: &Context, args: &MarkArgs) -> Result<String, CliError> {
    let Some(given) = &args.text else {
        let Some(mut prompter) = ctx.prompter() else {
            return Err(CliError::usage("the marker has no text", EXAMPLE));
        };
        let written = prompter.text(
            "What changed?",
            "It is added to the timeline, such as \"Curve Optimizer -5\".",
            &|text: &str| {
                if one_line(text).is_empty() {
                    Err("write at least a word")
                } else {
                    Ok(())
                }
            },
        )?;
        return Ok(one_line(&written));
    };
    Ok(one_line(given))
}

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] when the text is empty or missing where nothing may be asked,
/// [`CliError::Cancelled`] when the person cancels the question, and [`CliError::Store`] when the
/// database cannot be written.
pub fn run(ctx: &Context, args: &MarkArgs, out: &mut Output) -> Result<(), CliError> {
    // One line: a marker is a summary in a table, not a document.
    let text = text_of(ctx, args)?;
    if text.is_empty() {
        return Err(CliError::usage("the marker has no text", EXAMPLE));
    }
    let event = marker(&text, ctx.now, &Redactor::for_this_machine());
    let mut store = ctx.write_store()?;
    let added = store.record_events(std::slice::from_ref(&event), None)?;
    let mut page = out.page();
    page.text(&format!(
        "Marked {}: {}",
        out.clock().time_of_day(event.at),
        event.summary
    ));
    let mut notes = Vec::new();
    if added == 0 {
        notes.push(
            "A marker with this text was already stored in the same second, so nothing was added."
                .to_owned(),
        );
    }
    let data = json!({ "recorded": added > 0, "event": serde_json::to_value(&event)? });
    out.result("mark", ctx.now, &data, &page, &notes)
}
