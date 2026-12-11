use super::*;

#[test]
fn trim_times_take_seconds_minutes_and_hours() {
    for ok in ["0", "83", "1:23", "01:02:03", "12.5", "1:02.25"] {
        assert!(valid_time(ok), "{ok}");
    }
    for bad in ["", "1:", ":30", "1:234", "1:2:3:4", "abc", "1.", "-5", "1;rm"] {
        assert!(!valid_time(bad), "{bad}");
    }
}

#[test]
fn only_web_links_are_taken_once_each() {
    let text = "https://youtu.be/a\n  not a link\nftp://x\nhttp://e.com/v  https://youtu.be/a\nHTTPS://X.com/1";
    assert_eq!(links_in(text), vec!["https://youtu.be/a", "http://e.com/v", "HTTPS://X.com/1"]);
    assert!(links_in("--exec rm").is_empty());
}

#[test]
fn video_args_cap_the_height_and_end_with_the_link() {
    let o = Options::default();
    let a = ytdlp_args("https://e.com/v", Path::new("/tmp/out"), &o, None);
    assert_eq!(a[a.len() - 2..], ["--".to_string(), "https://e.com/v".to_string()]);
    assert!(a.windows(2).any(|w| w[0] == "-S" && w[1].starts_with("res:1080,vcodec:h264")));
    assert!(a.contains(&"--no-playlist".to_string()));
    assert!(!a.iter().any(|x| x == "--download-sections" || x == "--cookies-from-browser"));
}

#[test]
fn audio_args_trim_and_cookies() {
    let o = Options { mode: Mode::Audio, audio_format: "wav", trim_start: Some("1:00".into()), cookies: Some("chrome"), playlist: true, ..Options::default() };
    let a = ytdlp_args("https://e.com/v", Path::new("/tmp/out"), &o, Some(Path::new("/opt/homebrew/bin/ffmpeg")));
    let has = |x: &str, y: &str| a.windows(2).any(|w| w[0] == x && w[1] == y);
    assert!(has("--audio-format", "wav"));
    assert!(has("--download-sections", "*1:00-inf"));
    assert!(has("--cookies-from-browser", "chrome"));
    assert!(has("--ffmpeg-location", "/opt/homebrew/bin/ffmpeg"));
    assert!(a.contains(&"--yes-playlist".to_string()));
}

#[test]
fn progress_and_file_lines_are_read() {
    match parse_line("YOINK| 45.2%|2.10MiB/s|00:12") {
        Line::Progress(Some(p), text) => {
            assert!((p - 45.2).abs() < 1e-9);
            assert!(text.contains("45.2%"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(parse_line("YOINK|N/A|N/A|N/A"), Line::Progress(None, _)));
    assert_eq!(parse_line("YOINKFILE|/a/b [x].mp4"), Line::File("/a/b [x].mp4".into()));
    assert_eq!(parse_line("[Merger] Merging formats into"), Line::Processing);
    assert_eq!(parse_line("[youtube] abc: Downloading webpage"), Line::Other);
}

#[test]
fn errors_are_explained_in_plain_words() {
    let t = |s: &str| explain(&[s.to_string()]);
    assert!(t("ERROR: [youtube] x: Sign in to confirm you're not a bot").contains("signed in"));
    assert!(t("WARNING: No supported JavaScript runtime could be found").contains("deno"));
    assert!(t("ERROR: Unsupported URL: https://e.com").contains("doesn't support"));
    assert!(t("ERROR: unable to download video data: HTTP Error 403: Forbidden").contains("Update yt-dlp"));
    assert!(t("ERROR: [generic] x: Unable to download webpage: HTTP Error 404: Not Found").contains("wasn't found"));
    assert!(t("ERROR: [Errno 8] nodename nor servname provided").contains("internet"));
    assert_eq!(explain(&["something".into(), "ERROR: odd".into(), "after".into()]), "ERROR: odd");
    assert_eq!(explain(&[]), "yt-dlp failed.");
}

#[test]
fn only_files_inside_the_folder_are_imported() {
    let dir = std::env::temp_dir().join(format!("yoink-inside-{}", std::process::id()));
    let sub = dir.join("out");
    std::fs::create_dir_all(&sub).unwrap();
    let inner = sub.join("a.mp4");
    let outer = dir.join("b.mp4");
    std::fs::write(&inner, b"x").unwrap();
    std::fs::write(&outer, b"x").unwrap();
    assert!(inside(&sub, &inner));
    assert!(!inside(&sub, &outer));
    assert!(!inside(&sub, &sub.join("../b.mp4")));
    assert!(!inside(&sub, &sub.join("missing.mp4")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn options_are_checked() {
    assert_eq!(options_p(&json!({})).unwrap(), Options::default());
    let o = options_p(&json!({"mode": "both", "quality": "best", "cookies": "safari", "trimEnd": " 2:00 "})).unwrap();
    assert_eq!((o.mode, o.quality, o.cookies, o.trim_end.as_deref()), (Mode::Both, "best", Some("safari"), Some("2:00")));
    assert!(options_p(&json!({"mode": "gif"})).is_err());
    assert!(options_p(&json!({"cookies": "opera"})).is_err());
    assert!(options_p(&json!({"trimStart": "1:2:3:4"})).is_err());
}

#[test]
fn missing_programs_say_how_to_install_them() {
    let t = Tools::default();
    let m = t.missing().unwrap();
    assert!(m.contains("brew install yt-dlp ffmpeg"));
    let t = Tools { ytdlp: Some("/x".into()), ffmpeg: Some("/y".into()), deno: None };
    assert!(t.missing().is_none());
}

#[test]
fn a_download_without_links_is_refused_before_anything_runs() {
    let mut s = Session::default();
    assert!(s.execute("yoink.download", json!({"urls": ["not a link"]})).is_err());
    assert!(s.execute("yoink.download", json!({"urls": ["https://e.com/v"], "folder": "relative/path"})).is_err());
    assert!(s.yoink_jobs.is_empty() && s.jobs.is_empty());
    let st = s.execute("yoink.status", json!({})).unwrap();
    assert!(st["jobs"].as_array().unwrap().is_empty());
}

#[test]
fn arrived_files_land_in_the_yoink_bin() {
    let mut s = Session::default();
    let dir = crate::media_test_util::tmp_dir("yoink-import");
    let file = dir.join("clip.mov");
    crate::media_test_util::make_movie(&file, filmcraft_media::DemoScene::Plasma, 64, 36, 6);
    let arrived = Arc::new(Mutex::new(vec![file.to_string_lossy().into_owned()]));
    s.yoink_jobs.push(YoinkJob {
        job: 99,
        folder: dir.clone(),
        bin: DEFAULT_BIN.into(),
        links: Arc::default(),
        arrived: arrived.clone(),
        imported: 0,
        finished: false,
        epoch: s.document_epoch,
    });
    poll(&mut s);
    assert_eq!(s.yoink_jobs[0].imported, 1);
    assert!(s.yoink_jobs[0].finished, "no job record means finished");
    let bins: Vec<_> = s
        .project
        .root
        .children
        .iter()
        .filter_map(|e| match e {
            filmcraft_project::BinEntry::Bin(b) if b.name == DEFAULT_BIN => Some(b.children.len()),
            _ => None,
        })
        .collect();
    assert_eq!(bins, vec![1]);
    // a second poll with nothing new imports nothing and makes no second bin
    poll(&mut s);
    assert_eq!(s.yoink_jobs[0].imported, 1);
    let _ = std::fs::remove_dir_all(&dir);
}
