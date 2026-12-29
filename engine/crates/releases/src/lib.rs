//! Convert display tags to an ordered version. Preserve the original tag on disk.
use semver::{BuildMetadata, Prerelease};
pub use semver::{Version, VersionReq};

fn normalize(pre: &mut Prerelease) -> Option<()> {
    if let Some(rc) = pre.as_str().strip_prefix("rc")
        && !rc.is_empty()
        && rc.bytes().all(|b| b.is_ascii_digit())
    {
        let number = rc.parse::<u64>().ok()?;
        if number.to_string() != rc {
            return None;
        }
        *pre = Prerelease::new(&format!("rc.{number}")).ok()?;
    }
    Some(())
}

pub fn release(text: &str) -> Option<Version> {
    let text = text.trim();
    let tag = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let (mut v, fix) = if let Ok(v) = Version::parse(tag) {
        let fix = v.build.as_str().strip_prefix("rev.").map(str::to_owned);
        (v, fix)
    } else {
        let (base, fix) = tag.rsplit_once('.')?;
        let v = Version::parse(base).ok()?;
        if !(1..=12).contains(&v.patch) || !v.build.is_empty() {
            return None;
        }
        (v, Some(fix.to_owned()))
    };
    // Other build metadata never changes ordering. Semver's total Ord uses
    // numeric build identifiers, so rev.10 follows rev.2.
    v.build = if let Some(fix) = fix {
        let n = fix.parse::<u16>().ok()?;
        if !v.pre.is_empty() || !(1..=999).contains(&n) || fix != n.to_string() {
            return None;
        }
        BuildMetadata::new(&format!("rev.{n}")).ok()?
    } else {
        BuildMetadata::EMPTY
    };
    normalize(&mut v.pre)?;
    Some(v)
}

pub fn requirement(text: &str) -> Option<VersionReq> {
    if text.len() > 256 || text.trim().is_empty() {
        return None;
    }
    let mut req = VersionReq::parse(text).ok()?;
    for c in &mut req.comparators {
        normalize(&mut c.pre)?;
    }
    Some(req)
}

/// Save and pack ranges compare releases by precedence, including RCs between
/// stable boundaries. A plugin can additionally opt into prereleases explicitly.
pub fn accepts(range: &str, text: &str) -> bool {
    let (Some(v), Some(req)) = (release(text), requirement(range)) else {
        return false;
    };
    req.matches(&v)
        || (!v.pre.is_empty()
            && req.comparators.iter().all(|c| {
                use semver::Op;
                let (Some(minor), Some(patch)) = (c.minor, c.patch) else {
                    return false;
                };
                let mut limit = Version::new(c.major, minor, patch);
                limit.pre = c.pre.clone();
                match c.op {
                    Op::Greater => v > limit,
                    Op::GreaterEq => v >= limit,
                    Op::Less => v < limit,
                    Op::LessEq => v <= limit,
                    Op::Exact => v == limit,
                    _ => false,
                }
            }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbered_candidates_compare_numerically() {
        assert!(release("v1.7.1.10") > release("1.7.1.2"));
        assert!(release("v1.7.1.1") > release("1.7.1"));
        assert_eq!(release("v1.7.1.2"), release("1.7.1+rev.2"));
        assert!(release("v2.0.0") > release("1.9.12.7"));
        assert!(release("v1.7.2-rc1") > release("1.7.1.8"));
        assert!(release("v1.7.0-rc10") > release("1.7.0-rc2"));
        assert!(release("1.7.0-rc0").unwrap() < release("1.7.0").unwrap());
        assert_eq!(release("V1.7.0-rc2+dev"), release("1.7.0-rc.2"));
        assert_eq!(release("v1.7.0-rc00"), None);
        assert!(accepts(">=1.7.0-rc2, <1.7.0", "v1.7.0-rc10"));
        assert!(accepts(">=1.0.0, <2.0.0", "1.7.0-rc0"));
        assert!(!accepts(">=1.7.0", "1.7.0-rc0"));
        assert!(!accepts(">=1.7.0-rc10", "1.7.0-rc2"));
        assert!(!accepts(">=1.7.0-rc10", "bad"));
    }
}
