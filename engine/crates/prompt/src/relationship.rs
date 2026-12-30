//! A directional reference is usable only for this speaker and this addressee.
//! Keep the optional wire format here, independent of the session lifecycle.
use folio::Folio;
use serde_json::Value;
use world::Actor;

use crate::assemble::Ctx;

const SLOT: &str = "relations.v1";

fn role<'a>(ctx: &Ctx<'a>) -> Option<&'a str> {
    ctx.wording
        .term("user.you")
        .filter(|_| ctx.wording.uses_default_role(ctx.names))
}

pub fn listener(ctx: &Ctx<'_>) -> String {
    let who = match role(ctx) {
        Some(role) if role != ctx.names.user() => {
            ctx.wording
                .fill("harness.role", ctx.names, &[("role", role)])
        }
        _ => ctx.names.user().to_owned(),
    };
    ctx.wording
        .fill("harness.listener", ctx.names, &[("listener", &who)])
}

/// Only a host responding to the user gets its special form of address.
/// Private instructions, never the shared host section.
pub fn host_listener(ctx: &Ctx<'_>) -> String {
    if !ctx.wording.uses_default_role(ctx.names) {
        return listener(ctx);
    }
    match ctx.wording.term("host.address") {
        Some(address) if address != ctx.names.user() => {
            ctx.wording
                .fill("harness.host.address", ctx.names, &[("address", address)])
        }
        _ => listener(ctx),
    }
}

/// The visitor sees only the original question and who asked it. This
/// function deliberately has no access to the folio, trust or message log.
pub fn participant(ctx: &Ctx<'_>, name: &str, from_user: bool) -> String {
    let mut text = ctx
        .wording
        .fill("harness.identity", ctx.names, &[("name", name)]);
    if from_user {
        text.push(' ');
        text.push_str(&listener(ctx));
    }
    text
}

/// Only an established direct chat has a stable speaker/listener pair.
pub fn direct(
    ctx: &Ctx<'_>,
    folio: &Folio,
    speaker: &str,
    name: &str,
    tone: world::trust::Tone,
) -> folio::Result<String> {
    let mut text = participant(ctx, name, true);
    text.push(' ');
    text.push_str(ctx.wording.get(&format!("harness.tone.{}", tone.as_str())));
    if let Some(notes) = precedent(ctx, folio, speaker, &Actor::User)? {
        text.push('\n');
        text.push_str(&notes);
    }
    Ok(text)
}

fn display(folio: &Folio, id: &str) -> folio::Result<String> {
    Ok(folio
        .person(id)?
        .map(|p| p.display)
        .unwrap_or_else(|| id.to_owned()))
}

/// Resolve at most two short, verbatim ranges. Old folios, absent edges,
/// unsupported versions and stale pointers give no hint. Never look up the
/// reverse direction, even if only that person has an example.
pub fn precedent(
    ctx: &Ctx<'_>,
    folio: &Folio,
    speaker: &str,
    listener: &Actor,
) -> folio::Result<Option<String>> {
    if (listener == &Actor::User && role(ctx).is_none())
        || matches!(listener, Actor::Host)
        || listener.person().is_some_and(|p| p.as_str() == speaker)
    {
        return Ok(None);
    }
    let Some(body) = folio.prompt_extra(speaker, SLOT)? else {
        return Ok(None);
    };
    let Ok(data) = serde_json::from_str::<Value>(&body) else {
        return Ok(None);
    };
    if data["v"].as_u64() != Some(1) {
        return Ok(None);
    }
    let refs = match listener {
        Actor::User => &data["user"],
        Actor::Person(p) => &data["peers"][p.as_str()],
        Actor::Host => return Ok(None),
    };
    let Some(entries) = refs.as_array() else {
        return Ok(None);
    };
    let mut excerpts = Vec::new();
    for entry in entries.iter().take(2) {
        let Some((kind, id, start, count)) = reference(entry) else {
            continue;
        };
        let Some(unit) = folio.unit_by_id(id)? else {
            continue;
        };
        let owns = |who: &str| unit.persons.iter().any(|s| s == who);
        if listener.person().is_some_and(|p| !owns(p.as_str())) {
            continue;
        }
        let key = match kind {
            "address" if owns(speaker) => "harness.relation.address",
            "about" if listener.person().is_some() => "harness.relation.about",
            _ => continue,
        };
        let text: String = unit.text.chars().skip(start).take(count).collect();
        if text.chars().count() != count
            || text.chars().any(char::is_control)
            || text.contains("[#")
            || ctx.names.sub(&text) != text
        {
            continue;
        }
        let quote = Value::String(text).to_string();
        let line = ctx.wording.fill(key, ctx.names, &[("quote", &quote)]);
        if !excerpts.contains(&line) {
            excerpts.push(line);
        }
    }
    if excerpts.is_empty() {
        return Ok(None);
    }
    let name = display(folio, speaker)?;
    let to = match listener.person() {
        Some(p) => display(folio, p.as_str())?,
        None => ctx.wording.get("user.you").to_owned(),
    };
    Ok(Some(ctx.wording.fill(
        "harness.relation",
        ctx.names,
        &[
            ("name", &name),
            ("listener", &to),
            ("examples", &excerpts.join("\n")),
        ],
    )))
}

fn reference(value: &Value) -> Option<(&str, &str, usize, usize)> {
    let [kind, id, start, count] = value.as_array()?.as_slice() else {
        return None;
    };
    let id = id.as_str()?;
    let start = usize::try_from(start.as_u64()?).ok()?;
    let count = usize::try_from(count.as_u64()?).ok()?;
    if !(9..=90).contains(&count) || id.is_empty() || id.len() > 256 {
        return None;
    }
    Some((kind.as_str()?, id, start, count))
}
