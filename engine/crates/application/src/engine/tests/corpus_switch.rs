use super::*;
use media::CacheKey;

#[tokio::test]
async fn a_switch_logs_out_without_opening_or_unlocking_the_outgoing_save() {
    let mut r = rig();
    let e = &mut r.engine;
    name_user(e, "Ada").await;
    e.set_password(None, Some("secret".into())).await.unwrap();
    e.home.set_chosen_corpus(r._folio.path()).unwrap();
    let old = e.media.clone();
    let avatar = CacheKey::avatar("same");
    let files = [
        old.put(&avatar, "png", b"portrait").unwrap(),
        old.put(&CacheKey::notice(&"a".repeat(24)).unwrap(), "png", b"grid")
            .unwrap(),
        old.put(
            &CacheKey::speech(&profile("reader"), "model", None, "word"),
            "mp3",
            b"speech",
        )
        .unwrap(),
    ];
    let notes = e.home.avatars().join("notes.txt");
    std::fs::write(&notes, b"private").unwrap();
    let replacement = Arc::new(Mutex::new(None));
    let publish = replacement.clone();
    let home = e.home.clone();
    let next = fixture();
    e.ports.prepare_corpus = Some(Arc::new(move |selection| {
        let staged = Engine::open_configured(
            home.clone(),
            selection,
            Ports::default(),
            None,
            Params::default(),
        )?;
        assert!(staged.open_save().is_empty());
        assert_eq!(home.current_save().as_deref(), Some("default"));
        let publish = publish.clone();
        Ok(Box::new(move || {
            assert!(staged.home.current_save().is_none());
            *publish.lock().unwrap() = Some(staged);
        }))
    }));
    e.set_corpus(next.path().display().to_string())
        .await
        .unwrap();
    let staged = replacement.lock().unwrap().take().unwrap();
    assert_eq!(staged.app_status().await.unwrap().save, None);
    assert_eq!(
        e.home.chosen_corpus(),
        Some(next.path().canonicalize().unwrap())
    );
    assert_eq!(
        std::fs::read(e.home.root().join("current_save")).unwrap(),
        b""
    );
    assert!(e.open_save().is_empty() && e.open_password().is_none());
    assert_eq!(e.password_of("default"), None);
    assert!(e.is_retired() && e.held.lock().unwrap().is_none());
    assert_eq!(r.spy.calls.lock().unwrap().last().unwrap(), "world ");
    assert!(files.iter().all(|p| !p.exists()));
    assert_eq!(std::fs::read(notes).unwrap(), b"private");
    assert!(old.put(&avatar, "png", b"late").is_err());
    assert!(staged.media.get(&avatar).is_none());
    assert_eq!(e.switch_save("default".into()).await, Err(ApiError::Busy));
    assert_eq!(
        e.set_corpus(next.path().display().to_string()).await,
        Err(ApiError::Busy)
    );
    assert_eq!(
        staged.switch_save("default".into()).await,
        Err(ApiError::Locked)
    );
    staged
        .unlock("default".into(), "secret".into())
        .await
        .unwrap();
    staged.switch_save("default".into()).await.unwrap();
    assert_eq!(
        staged.settings().await.unwrap().user_name.as_deref(),
        Some("Ada")
    );
}

#[tokio::test]
async fn cancellation_invalid_roster_and_failed_preparation_preserve_selection_and_cache() {
    let mut r = rig();
    let e = &mut r.engine;
    e.set_password(None, Some("keep".into())).await.unwrap();
    e.home.set_chosen_corpus(r._folio.path()).unwrap();
    e.home.set_current_save("default").unwrap();
    let avatar = CacheKey::avatar("source");
    let file = e.media.put(&avatar, "png", b"keep").unwrap();
    e.ports.choose_file = Some(Arc::new(|| None));
    assert_eq!(e.choose_corpus().await, Ok(None));
    let mut corrupt = Builder::new();
    corrupt.person("amy", None);
    corrupt
        .conn()
        .execute_batch("UPDATE persons SET display = x'ff'")
        .unwrap();
    let corrupt = corrupt.finish();
    let path = corrupt.path().display().to_string();
    assert!(corpus::choose(&path).is_ok());
    assert!(matches!(
        e.set_corpus(path).await,
        Err(ApiError::Invalid { .. })
    ));

    let next = fixture();
    let path = next.path().display().to_string();
    r.spy.busy.store(true, Ordering::Relaxed);
    assert_eq!(e.set_corpus(path.clone()).await, Err(ApiError::Busy));
    r.spy.busy.store(false, Ordering::Relaxed);
    {
        let _lease = e.active_save().unwrap();
        assert_eq!(e.set_corpus(path.clone()).await, Err(ApiError::Busy));
    }
    e.ports.prepare_corpus = Some(Arc::new(|_| Err(ApiError::Busy)));
    assert_eq!(e.set_corpus(path).await, Err(ApiError::Busy));
    assert!(!e.is_retired());
    assert_eq!(e.media.get(&avatar), Some(file));
    assert_eq!(e.home.chosen_corpus().as_deref(), Some(r._folio.path()));
    assert_eq!(e.home.current_save().as_deref(), Some("default"));
    assert_eq!(e.open_save(), "default");
    assert!(e.open_password().is_some());
}

#[tokio::test]
async fn a_pending_native_picker_excludes_tray_and_window_switches() {
    let mut r = rig();
    let (opened, started) = tokio::sync::oneshot::channel();
    let once = Mutex::new(Some(opened));
    let (close, closed) = std::sync::mpsc::channel();
    let closed = Mutex::new(closed);
    r.engine.ports.choose_file = Some(Arc::new(move || {
        once.lock().unwrap().take().unwrap().send(()).unwrap();
        closed
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        None
    }));
    let e = Arc::new(r.engine);
    let picker = e.clone();
    let first = tokio::spawn(async move { picker.choose_corpus().await });
    started.await.unwrap();
    assert_eq!(e.choose_corpus().await, Err(ApiError::Busy));
    let path = r._folio.path().display().to_string();
    assert_eq!(e.set_corpus(path.clone()).await, Err(ApiError::Busy));
    close.send(()).unwrap();
    assert_eq!(first.await.unwrap(), Ok(None));
    assert_eq!(e.open_save(), "default");
    // Even an explicit re-selection of the same file is a logout.
    e.set_corpus(path).await.unwrap();
    assert_eq!(e.home.current_save(), None);
    assert_eq!(e.open_save(), "");
}

#[tokio::test]
async fn failed_pointer_commit_drops_staged_replacement_and_keeps_world() {
    let mut r = rig();
    let e = &mut r.engine;
    let next = fixture();
    e.ports.prepare_corpus = Some(Arc::new(|_| {
        Ok(Box::new(|| panic!("published on failure")))
    }));
    std::fs::create_dir(e.home.root().join("corpus_path")).unwrap();
    assert!(matches!(
        e.set_corpus(next.path().display().to_string()).await,
        Err(ApiError::Io { .. })
    ));
    assert_eq!(e.open_save(), "default");
    assert_eq!(e.home.current_save().as_deref(), Some("default"));
    assert!(e.active_save().is_ok());
    assert!(!e.is_retired());
    assert!(r.spy.calls.lock().unwrap().is_empty());
}

#[test]
fn only_one_switch_can_publish_even_with_outstanding_engine_handles() {
    let mut r = rig();
    let (started, entered) = std::sync::mpsc::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    r.engine.ports.prepare_corpus = Some(Arc::new(move |_| {
        started.send(()).unwrap();
        wait.lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        Ok(Box::new(|| {}))
    }));
    let e = &r.engine;
    let next = fixture();
    let path = next.path().display().to_string();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| e.set_corpus_impl(&path));
        entered
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(e.set_corpus_impl(&path), Err(ApiError::Busy));
        assert_eq!(e.log_out_impl(), Err(ApiError::Busy));
        assert!(e.home.chosen_corpus().is_none());
        assert_eq!(e.open_save(), "default");
        resume.send(()).unwrap();
        first.join().unwrap().unwrap();
    });
    assert_eq!(
        e.home.chosen_corpus(),
        Some(next.path().canonicalize().unwrap())
    );
    assert_eq!(e.home.current_save(), None);
    assert_eq!(e.set_corpus_impl(&path), Err(ApiError::Busy));
}

#[tokio::test]
async fn switching_from_an_existing_picker_replaces_a_missing_save_marker() {
    let r = rig();
    r.engine.home.set_current_save("missing").unwrap();
    let e = reopen(&r, None);
    assert_eq!(e.open_save(), "");
    assert_eq!(
        e.home.start_save(),
        Start::Pick {
            missing: Some("missing".into())
        }
    );
    e.set_corpus(r._folio.path().display().to_string())
        .await
        .unwrap();
    assert_eq!(e.home.start_save(), Start::Pick { missing: None });
}

#[tokio::test]
async fn a_file_changed_during_staging_cannot_be_committed() {
    let mut r = rig();
    let e = &mut r.engine;
    let next = fixture();
    // WAL permits a concurrent edit even where an open file cannot be replaced.
    let path = next.path().to_path_buf();
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    e.ports.prepare_corpus = Some(Arc::new(move |_| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("INSERT OR REPLACE INTO manifest VALUES ('custom', '1')", [])
            .unwrap();
        Ok(Box::new(|| panic!("published a stale selection")))
    }));
    assert!(matches!(
        e.set_corpus(next.path().display().to_string()).await,
        Err(ApiError::Io { .. })
    ));
    assert_eq!(e.home.current_save().as_deref(), Some("default"));
    assert_eq!(e.open_save(), "default");
    assert!(e.home.chosen_corpus().is_none());
    assert!(!e.is_retired());
}
