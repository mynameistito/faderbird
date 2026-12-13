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
            "name":format!("VoxArc-0.10.0-{}", platform().unwrap().0),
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
        ("/assets/0/name", json!("VoxArc-0.10.0-other.pkg")),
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
