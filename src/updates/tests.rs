use super::*;
use serde_json::json;

fn data() -> Vec<u8> {
    let mut body = vec![0; 4096];
    let magic = platform().unwrap().1;
    body[..magic.len()].copy_from_slice(magic);
    body
}

fn fixture() -> serde_json::Value {
    json!({
        "tag_name":"v0.10.0","draft":false,"prerelease":false,"body":"What changed",
        "assets":[{
            "name":format!("Faderbird-0.10.0-{}", platform().unwrap().0),
            "id":17, "state":"uploaded","size":data().len(),
            "digest":format!("sha256:{:x}",Sha256::digest(data()))
        }]
    })
}

fn offer(json: serde_json::Value) -> Result<Option<Offer>> {
    serde_json::from_value::<Release>(json)?.offer(&Version::new(0, 9, 9))
}

#[test]
fn only_new_stable_releases_with_an_exact_platform_digest_are_offered() {
    let found = offer(fixture()).unwrap().unwrap();
    assert_eq!(found.version, Version::new(0, 10, 0));
    for old in ["v0.9.9", "v0.8.0"] {
        let mut item = fixture();
        item["tag_name"] = old.into();
        assert!(offer(item).unwrap().is_none());
    }
    for (field, value) in [
        ("/draft", json!(true)),
        ("/prerelease", json!(true)),
        ("/tag_name", json!("v0.10.0-rc.1")),
        ("/tag_name", json!("../0.10.0")),
        ("/assets/0/name", json!("Faderbird-0.10.0-other.pkg")),
        ("/assets/0/digest", json!(null)),
        ("/assets/0/digest", json!("sha256:bad")),
        ("/assets/0/size", json!(0)),
        ("/assets/0/size", json!(1024 * 1024 * 1024)),
        ("/assets/0/state", json!("open")),
    ] {
        let mut item = fixture();
        *item.pointer_mut(field).unwrap() = value;
        assert!(offer(item).is_err(), "{field}");
    }
}

#[test]
fn a_changed_installer_is_rejected_and_removed_before_launch() -> Result<()> {
    let package = Package {
        offer: offer(fixture())?.unwrap(),
        folder: tempfile::tempdir()?,
    };
    let path = package.path();
    let mut body = data();
    std::fs::write(&path, &body)?;
    package.verify()?;
    body[200] ^= 1;
    std::fs::write(&path, body)?;
    let result = package.install();
    assert!(matches!(result, Err(e) if e.to_string().contains("SHA-256")));
    assert!(!path.exists());
    Ok(())
}

#[test]
#[ignore = "downloads the current release from GitHub without installing"]
fn verify_published_installer() -> Result<()> {
    let release = github::latest()?;
    let offer = release
        .offer(&Version::new(0, 0, 0))?
        .context("No published release")?;
    let package = offer.download()?;
    package.verify()?;
    println!(
        "Verified {} ({} bytes)",
        package.offer.filename(),
        package.offer.asset.size
    );
    Ok(())
}

#[test]
fn failed_autosave_blocks_install_until_a_retry_succeeds() -> Result<()> {
    let mut pending = Some(std::time::Instant::now());
    assert!(crate::save_pending(&mut pending, || bail!("test disk full")).is_err());
    assert!(pending.is_some_and(|t| t > std::time::Instant::now()));

    let package = Package {
        offer: offer(fixture())?.unwrap(),
        folder: tempfile::tempdir()?,
    };
    let path = package.path();
    std::fs::write(&path, data())?;
    let verified = package.verify()?;
    let result = Completed::Launch(package, verified)
        .finish(|| crate::save_pending(&mut pending, || bail!("test disk still full")));
    assert!(matches!(result, Err(e) if e.to_string().contains("Could not save")));
    assert!(pending.is_some());
    assert!(!path.exists());
    crate::save_pending(&mut pending, || Ok(()))?;
    assert!(pending.is_none());
    crate::save_pending(&mut pending, || panic!("saved twice"))?;
    Ok(())
}

#[test]
fn apt_fallback_quotes_the_verified_path_as_one_argument() {
    let path = std::env::temp_dir().join("Faderbird's local package $test.deb");
    let command = apt_command(&path).unwrap();
    assert_eq!(
        shlex::split(&command).unwrap(),
        ["sudo", "apt", "install", path.to_str().unwrap()]
    );
    assert!(apt_command(Path::new("relative.deb")).is_none());
    assert!(apt_command(&std::env::temp_dir().join("multi\nline.deb")).is_none());
}

#[test]
fn cleanup_preserves_recent_packages_and_unrelated_files() -> Result<()> {
    let cache = tempfile::tempdir()?;
    let legacy = cache.path().join("voxarc-update-old");
    std::fs::create_dir(&legacy)?;
    let old = legacy.join(format!("VoxArc-0.6.0-{}", platform()?.0));
    let mismatched = legacy.join(format!("Faderbird-0.7.0-{}", platform()?.0));
    for path in [&old, &mismatched] {
        File::create(path)?.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400),
        )?;
    }
    let staging = cache.path().join("faderbird-update-empty");
    std::fs::create_dir(&staging)?;
    let older = cache.path().join("faderbird-update-older");
    let newer = cache.path().join("faderbird-update-newer");
    let other = cache.path().join("other");
    let file = format!("Faderbird-0.10.0-{}", platform()?.0);
    for folder in [&older, &newer, &other] {
        std::fs::create_dir(folder)?;
        let artifact = File::create(folder.join(&file))?;
        if folder != &newer {
            artifact.set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400),
            )?;
        }
    }
    std::fs::write(older.join("user.txt"), "keep")?;
    expire_packages(cache.path());
    assert!(!older.join(&file).exists());
    assert!(!old.exists());
    assert!(mismatched.is_file());
    assert!(staging.is_dir());
    assert!(newer.join(&file).is_file());
    assert!(other.join(&file).is_file());
    assert!(older.join("user.txt").is_file());
    Ok(())
}
