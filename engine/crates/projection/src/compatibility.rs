//! Shared compatibility policy for the picker, actual save opens and lazy chat agents.
//! Schema migrations and file I/O stay with the owner of the database.
use api::views::VersionChange;
pub use api::views::VersionStamp;
pub use releases::release;

fn matches(range: &str, version: Option<&str>) -> bool {
    version.is_some_and(|text| releases::accepts(range, text))
}

/// Files without a pack binding predate release ranges. Bind them on first use.
/// A declared range on either side must allow the other release.
pub fn pack_conflict(saved: &VersionStamp, running: &VersionStamp) -> Option<VersionChange> {
    let name = saved.pack.as_deref().filter(|s| !s.is_empty());
    if let (Some(previous), Some(current)) = (name, &running.pack)
        && previous != current
    {
        return Some(VersionChange::OtherPack);
    }
    if saved.pack_range.as_deref().is_some_and(|range| {
        name.is_none() || running.pack.is_none() || !matches(range, running.pack_version.as_deref())
    }) || (name.is_some()
        && running
            .pack_range
            .as_deref()
            .is_some_and(|range| !matches(range, saved.pack_version.as_deref())))
    {
        return Some(VersionChange::PackOutOfRange);
    }
    None
}

/// Fields to commit as a unit after compatibility was checked. A pack with
/// no explicit policy must not silently clear an existing restriction.
pub fn binding<'a>(
    saved: &'a VersionStamp,
    current: &'a VersionStamp,
) -> Result<Option<world::meta::PackStamp<'a>>, VersionChange> {
    if let Some(change) = pack_conflict(saved, current) {
        return Err(change);
    }
    Ok(current.pack.as_deref().map(|name| world::meta::PackStamp {
        name,
        version: current.pack_version.as_deref().unwrap_or_default(),
        range: current
            .pack_range
            .as_deref()
            .or(saved.pack_range.as_deref()),
        fingerprint: current.pack_fingerprint.as_deref(),
    }))
}

pub fn stamp_view(s: world::meta::Stamp) -> VersionStamp {
    VersionStamp {
        app: s.app,
        pack: s.pack,
        pack_version: s.pack_version,
        pack_range: s.pack_range,
        pack_fingerprint: s.pack_fingerprint,
        schema: u32::try_from(s.schema).unwrap_or(0),
    }
}

#[cfg(feature = "corpus")]
pub fn running(manifest: Option<&folio::Manifest>, pack_range: Option<String>) -> VersionStamp {
    VersionStamp {
        app: Some(api::VERSION.to_owned()),
        pack: manifest.map(|m| m.pack.clone()),
        pack_version: manifest.map(|m| m.pack_version.trim().to_owned()),
        pack_range,
        pack_fingerprint: manifest
            .map(|m| m.build_fingerprint.clone())
            .filter(|s| !s.is_empty()),
        schema: world::SCHEMA_VERSION as u32,
    }
}

/// Search consumers never start a chat. Validate both the foreground corpus
/// and the independently opened index used by the agent.
#[cfg(feature = "corpus")]
pub fn check_chat(folio: &folio::Folio) -> folio::Result<Option<String>> {
    let m = folio.manifest();
    let invalid = || folio::Error::UnmetRequirement {
        requirement: "chat_versions".into(),
    };
    let raw = folio
        .manifest_field::<std::collections::BTreeMap<String, String>>("chat_versions")
        .map_err(|_| invalid())?;
    if m.requires.iter().any(|r| r == "chat_versions") != raw.is_some()
        || raw.as_ref().is_some_and(|map| {
            map.is_empty()
                || map.iter().any(|(k, v)| {
                    !matches!(k.as_str(), "app" | "saves") || v.is_empty() || v.len() > 256
                })
        })
    {
        return Err(invalid());
    }
    folio
        .conversation()
        .map_err(|_| folio::Error::UnmetRequirement {
            requirement: "conversation".into(),
        })?;
    folio
        .check_prompt_slots()
        .map_err(|_| folio::Error::UnmetRequirement {
            requirement: "prompts".into(),
        })?;
    let mut fields = raw.unwrap_or_default();
    if let Some(req) = fields.get("app")
        && !matches(req, Some(api::VERSION))
    {
        return Err(folio::Error::UnmetRequirement {
            requirement: format!("app {req} (running {})", api::VERSION),
        });
    }
    if let Some(req) = fields.get("saves")
        && (m.pack.trim().is_empty() || !matches(req, Some(&m.pack_version)))
    {
        return Err(folio::Error::UnmetRequirement {
            requirement: format!("save releases {req} (pack {})", m.pack_version),
        });
    }
    Ok(fields.remove("saves"))
}
