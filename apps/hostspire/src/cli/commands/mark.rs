//! `hostspire mark TEXT`: a marker in the timeline, so a change can be judged by before and after.

use serde_json::json;

use crate::cli::args::MarkArgs;
use crate::cli::context::Context;
use crate::cli::error::CliError;
use crate::cli::output::Output;
use crate::collect::Redactor;
use crate::collect::stability::marker;

/// Runs the command.
///
/// # Errors
///
/// [`CliError::Usage`] when the text is empty, and [`CliError::Store`] when the database cannot
/// be written.
pub fn run(ctx: &Context, args: &MarkArgs, out: &mut Output) -> Result<(), CliError> {
    // One line: a marker is a summary in a table, not a document.
    let text = args.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err(CliError::usage(
            "the marker has no text",
            "write what changed, such as `hostspire mark \"Curve Optimizer -5\"`",
        ));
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
