//! Original files go into a message only after explicit user confirmation.
use crate::{UPLOAD_MAX, base64_decode};
use api::views::ImagePart;

pub fn validate(part: &ImagePart) -> Option<Vec<u8>> {
    let name = part.file_name.as_deref()?;
    if name.trim().is_empty()
        || name.len() > 255
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
        || part.data_base64.len() > UPLOAD_MAX.div_ceil(3) * 4
    {
        return None;
    }
    let bytes = base64_decode(&part.data_base64)?;
    if bytes.is_empty() || bytes.len() > UPLOAD_MAX {
        return None;
    }
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match (part.mime.as_str(), ext.as_str()) {
        ("application/pdf", "pdf") if bytes.starts_with(b"%PDF-") => (),
        ("text/plain", "txt" | "md" | "csv" | "json" | "log")
            if !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok() => {}
        _ => return None,
    }
    Some(bytes)
}
