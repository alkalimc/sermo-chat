//! The home-wide, hand-editable settings document. Only change the requested
//! sections. A credential transaction may hold this guard across its rollback.
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, Item, Table};

pub const NAME: &str = "settings.toml";
fn parse(text: &str) -> io::Result<DocumentMut> {
    text.parse().map_err(|_: toml_edit::TomlError| {
        io::Error::new(io::ErrorKind::InvalidData, "invalid settings.toml")
    })
}

pub fn read(root: &Path) -> io::Result<toml::Table> {
    let raw = match fs::read_to_string(root.join(NAME)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(toml::Table::new()),
        result => result?,
    };
    toml::from_str(&raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid settings.toml"))
}

pub fn get<T: DeserializeOwned>(root: &Path, key: &str) -> io::Result<Option<T>> {
    let mut value = read(root)?;
    value
        .remove(key)
        .map(|v| {
            v.try_into().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, format!("invalid {key} setting"))
            })
        })
        .transpose()
}

pub struct Edit {
    _lock: File,
    path: PathBuf,
    original: Option<String>,
    doc: DocumentMut,
}
impl Edit {
    pub fn open(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let path = root.join(NAME);
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("settings.write.lock"))?;
        lock.lock()?;
        let original = match fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let doc = parse(original.as_deref().unwrap_or(""))?;
        Ok(Self {
            _lock: lock,
            path,
            original,
            doc,
        })
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.doc.contains_key(key)
    }

    pub fn original(&self) -> Option<&str> {
        self.original.as_deref()
    }
    pub fn merge(&mut self, text: &str, owned: &[&str]) -> io::Result<()> {
        let patch = parse(text)?;
        for key in owned {
            self.doc.remove(key);
        }
        for (key, value) in patch.iter() {
            if self.doc.contains_key(key) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate configuration group",
                ));
            }
            self.doc.insert(key, value.clone());
        }
        Ok(())
    }
    pub fn put<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> io::Result<()> {
        let mut patch = toml::Table::new();
        patch.insert(
            key.to_owned(),
            toml::Value::try_from(value).map_err(io::Error::other)?,
        );
        let mut parsed = parse(&toml::to_string(&patch).map_err(io::Error::other)?)?;
        let item = parsed
            .remove(key)
            .ok_or_else(|| io::Error::other("missing value"))?;
        fn update(t: &mut Table, k: &str, item: Item) {
            if let Some(original) = t.get_mut(k).and_then(|v| v.as_value_mut())
                && let Some(mut replacement) = item.as_value().cloned()
            {
                *replacement.decor_mut() = original.decor().clone();
                *original = replacement;
            } else {
                t.insert(k, item);
            }
        }
        update(self.doc.as_table_mut(), key, item);
        Ok(())
    }
    /// Replace just the fields this reader owns. Reset omitted known fields,
    /// keeping the others (including future versions' settings) untouched.
    pub fn replace_fields<T: Serialize>(
        &mut self,
        key: &str,
        value: &T,
        owns: impl Fn(&str) -> bool,
    ) -> io::Result<()> {
        let mut source = toml::Table::new();
        source.insert(
            key.into(),
            toml::Value::try_from(value).map_err(io::Error::other)?,
        );
        let doc = parse(&toml::to_string(&source).map_err(io::Error::other)?)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid configuration group");
        let patch = doc
            .get(key)
            .and_then(Item::as_table_like)
            .ok_or_else(invalid)?;
        let group = self
            .doc
            .entry(key)
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or_else(invalid)?;
        let removed: Vec<_> = group
            .iter()
            .filter(|(k, _)| owns(k) && !patch.contains_key(k))
            .map(|(k, _)| k.to_owned())
            .collect();
        for k in removed {
            group.remove(&k);
        }
        for (name, v) in patch.iter() {
            if !owns(name) {
                return Err(invalid());
            }
            if let Some(old) = group.get_mut(name).and_then(Item::as_value_mut)
                && let Some(mut new) = v.as_value().cloned()
            {
                *new.decor_mut() = old.decor().clone();
                *old = new;
            } else {
                group.insert(name, v.clone());
            }
        }
        Ok(())
    }
    pub fn commit(&self) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        let text = self.doc.to_string();
        parse(&text)?;
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }
}
/// Fixed-field owners always serialize every field they control. Preserve
/// fields contributed by future versions and other readers.
pub fn update_group<T: Serialize>(root: &Path, key: &str, fields: &T) -> io::Result<()> {
    let mut edit = Edit::open(root)?;
    let fields = toml::Value::try_from(fields).map_err(io::Error::other)?;
    let known = fields
        .as_table()
        .ok_or_else(|| io::Error::other("expected settings group"))?;
    edit.replace_fields(key, &fields, |name| known.contains_key(name))?;
    edit.commit()
}

pub fn set<T: Serialize + ?Sized>(root: &Path, key: &str, value: &T) -> io::Result<()> {
    let mut edit = Edit::open(root)?;
    edit.put(key, value)?;
    edit.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simultaneous_changes_retain_unrelated_settings_and_comments() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        fs::write(
            p.join(NAME),
            "# handwritten\nlanguage = 'en' # preference\n[future]\nx = 17\n",
        )
        .unwrap();
        std::thread::scope(|scope| {
            for i in 0..12 {
                scope.spawn(move || set(p, &format!("choice_{i}"), &i).unwrap());
            }
        });
        set(p, "language", "corpus").unwrap();
        let text = fs::read_to_string(p.join(NAME)).unwrap();
        assert!(
            text.contains("# preference")
                && text.contains("# handwritten")
                && text.contains("x = 17")
        );
        for i in 0..12 {
            assert_eq!(get::<i32>(p, &format!("choice_{i}")).unwrap(), Some(i));
        }
    }
    #[test]
    fn group_updates_preserve_future_fields_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        for raw in [
            "[network]\nmode='auto' # keep\nfuture=17\n",
            "network={mode='auto',future=17}\n",
        ] {
            fs::write(dir.path().join(NAME), raw).unwrap();
            let fields = std::collections::BTreeMap::from([("mode", "direct")]);
            update_group(dir.path(), "network", &fields).unwrap();
            let saved = read(dir.path()).unwrap();
            assert_eq!(saved["network"]["future"].as_integer(), Some(17));
            assert_eq!(saved["network"]["mode"].as_str(), Some("direct"));
            if raw.contains("# keep") {
                assert!(
                    fs::read_to_string(dir.path().join(NAME))
                        .unwrap()
                        .contains("# keep")
                );
            }
        }
    }
    #[test]
    fn never_replace_broken_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        fs::write(&path, "[oops").unwrap();
        assert!(set(root.path(), "language", "en").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "[oops");
    }
}
