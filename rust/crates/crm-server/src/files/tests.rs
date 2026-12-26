use super::*;
use axum::body::{Bytes, to_bytes};
use std::{fs, os::unix::fs::symlink, process, time::SystemTime};

struct Site {
    temp: PathBuf,
    files: Arc<Files>,
}

impl Site {
    fn new() -> Self {
        let temp = env::temp_dir().join(format!(
            "crm-files-{}-{:?}-{}",
            process::id(),
            std::thread::current().id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&temp).unwrap();
        let root = temp.join("dist");
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("index.html"), "welcome").unwrap();
        fs::write(root.join("assets/a.js"), "0123456789").unwrap();
        File::options()
            .write(true)
            .open(root.join("assets/a.js"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_micros(1_234_800))
            .unwrap();
        Self {
            temp,
            files: Arc::new(Files {
                root,
                policy: CONTENT_SECURITY_POLICY,
                embed: None,
                telegram: false,
            }),
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        fields: &[(HeaderName, &str)],
    ) -> Option<Response> {
        let mut headers = HeaderMap::new();
        for (k, v) in fields {
            headers.append(k, v.parse().unwrap());
        }
        self.files
            .handle(&method, &path.parse().unwrap(), &headers)
            .await
    }

    async fn get(&self, path: &str) -> Response {
        self.request(Method::GET, path, &[]).await.unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.temp).unwrap();
    }
}

async fn bytes(reply: Response) -> Bytes {
    to_bytes(reply.into_body(), 1024 * 1024).await.unwrap()
}

#[tokio::test]
async fn headers_and_head() {
    let site = Site::new();
    let res = site.get("/assets/a.js?query=x").await;
    assert_eq!(res.status(), 200);
    let h = res.headers();
    assert_eq!(h[CONTENT_SECURITY_POLICY], CSP);
    assert_eq!(h[X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h[REFERRER_POLICY], "strict-origin-when-cross-origin");
    assert_eq!(h[CACHE_CONTROL], "public, max-age=0");
    assert_eq!(h[ACCEPT_RANGES], "bytes");
    assert_eq!(h[CONTENT_TYPE], "text/javascript; charset=utf-8");
    assert_eq!(h[CONTENT_LENGTH], "10");
    assert_eq!(h[LAST_MODIFIED], "Thu, 01 Jan 1970 00:00:01 GMT");
    assert_eq!(h[ETAG], r#"W/"a-4d3""#);
    let head = site
        .request(Method::HEAD, "/assets/a.js", &[])
        .await
        .unwrap();
    assert_eq!(head.headers(), h);
    assert!(bytes(head).await.is_empty());
    assert_eq!(bytes(res).await, "0123456789");
}

#[tokio::test]
async fn every_built_type_and_new_files_without_restart() {
    let site = Site::new();
    for (ext, ty) in [
        ("html", "text/html; charset=utf-8"),
        ("js", "text/javascript; charset=utf-8"),
        ("css", "text/css; charset=utf-8"),
        ("woff2", "font/woff2"),
        ("svg", "image/svg+xml"),
        ("webp", "image/webp"),
        ("jpg", "image/jpeg"),
        ("png", "image/png"),
        ("unknown", "application/octet-stream"),
    ] {
        let path = format!("/new.{ext}");
        assert_eq!(bytes(site.get(&path).await).await, "welcome");
        fs::write(site.files.root.join(&path[1..]), [0, 255]).unwrap();
        let reply = site.get(&path).await;
        assert_eq!(reply.headers()[CONTENT_TYPE], ty);
        assert_eq!(bytes(reply).await.as_ref(), [0, 255]);
    }
    fs::write(site.files.root.join("replacement"), "updated").unwrap();
    fs::rename(
        site.files.root.join("replacement"),
        site.files.root.join("index.html"),
    )
    .unwrap();
    assert_eq!(bytes(site.get("/").await).await, "updated");
    assert_eq!(bytes(site.get("/assets/a.js").await).await, "0123456789");
}

#[tokio::test]
async fn fallback_and_decoding() {
    let site = Site::new();
    fs::write(site.files.root.join("я +.css"), "body{}").unwrap();
    for path in [
        "/",
        "/deals/7",
        "/api",
        "/apiX",
        "/API/missing",
        "/assets/missing.js",
        "/assets/",
        "/assets/a.js/",
        "/robots.txt",
        "/favicon.ico",
        "/embed/reports",
        "/telegram",
        "/a%00",
        "/crm/assets/a.js",
    ] {
        let reply = site.get(path).await;
        assert_eq!(reply.status(), 200, "{path}");
        assert_eq!(bytes(reply).await, "welcome", "{path}");
    }
    for path in [
        "/assets//a.js",
        "/%61ssets%2Fa.js",
        "/x/../assets/./a.js",
        "/.hidden/%2E%2E/assets/a.js",
    ] {
        assert_eq!(bytes(site.get(path).await).await, "0123456789", "{path}");
    }
    assert_eq!(bytes(site.get("/%D1%8F%20+.css").await).await, "body{}");
    for path in ["/%", "/%A", "/%GG", "/%FF", "/%ED%A0%80"] {
        let reply = site.get(path).await;
        assert_eq!(reply.status(), 500);
        assert_eq!(
            reply.headers()[CONTENT_TYPE],
            "application/json; charset=utf-8"
        );
        assert_eq!(bytes(reply).await, ERROR);
    }
    fs::remove_file(site.files.root.join("index.html")).unwrap();
    assert_eq!(site.get("/missing").await.status(), 500);
}

#[tokio::test]
async fn cannot_read_parent_hidden_or_symlink_targets() {
    let site = Site::new();
    let root = &site.files.root;
    fs::write(site.temp.join("outside"), "private").unwrap();
    fs::write(root.join(".env"), "hidden").unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "hidden").unwrap();
    symlink("../outside", root.join("link")).unwrap();
    symlink("..", root.join("dir")).unwrap();
    for path in [
        "/../outside",
        "/%2E%2E%2foutside",
        "/assets/../../outside",
        "/..%5Coutside",
        "/%252e%252e/outside",
        "/.env",
        "/%2eenv",
        "/.git/config",
        "/link",
        "/dir/outside",
    ] {
        assert_eq!(bytes(site.get(path).await).await, "welcome", "{path}");
    }
    fs::remove_file(root.join("index.html")).unwrap();
    symlink("../outside", root.join("index.html")).unwrap();
    assert_eq!(bytes(site.get("/").await).await, ERROR);
}

#[tokio::test]
async fn directory_with_and_without_slash() {
    let site = Site::new();
    fs::write(site.files.root.join("assets/index.html"), "directory").unwrap();
    assert_eq!(bytes(site.get("/assets/").await).await, "directory");
    let reply = site.get("//assets?a=1&b=2").await;
    assert_eq!(reply.status(), 301);
    assert_eq!(reply.headers()[LOCATION], "/assets/?a=1&b=2");
    assert_eq!(
        reply.headers()[CONTENT_SECURITY_POLICY],
        "default-src 'none'"
    );
    assert!(!reply.headers().contains_key(ETAG));
    assert!(String::from_utf8_lossy(&bytes(reply).await).contains("/assets/?a=1&amp;b=2"));
    assert_eq!(
        site.get("/assets%2f").await.headers()[LOCATION],
        "/assets%2f/"
    );
}

#[tokio::test]
async fn validators_precede_range_and_no_cache_disables_304() {
    let site = Site::new();
    let date = "Thu, 01 Jan 1970 00:00:01 GMT";
    for fields in [
        vec![(IF_NONE_MATCH, "*")],
        vec![(IF_NONE_MATCH, "\"other\", \"a-4d3\""), (RANGE, "bytes=9-")],
        vec![(IF_MODIFIED_SINCE, date)],
        vec![(IF_NONE_MATCH, "\"other\""), (IF_NONE_MATCH, "W/\"a-4d3\"")],
    ] {
        for method in [Method::GET, Method::HEAD] {
            let reply = site.request(method, "/assets/a.js", &fields).await.unwrap();
            assert_eq!(reply.status(), 304);
            assert!(!reply.headers().contains_key(CONTENT_LENGTH));
            assert!(!reply.headers().contains_key(CONTENT_TYPE));
            assert_eq!(reply.headers()[LAST_MODIFIED], date);
            assert!(bytes(reply).await.is_empty());
        }
    }
    for fields in [
        vec![(IF_NONE_MATCH, "\"wrong\""), (IF_MODIFIED_SINCE, date)],
        vec![(IF_NONE_MATCH, "*"), (CACHE_CONTROL, "public, no-cache")],
        vec![(IF_RANGE, "\"other\""), (RANGE, "bytes=1-")],
    ] {
        assert_eq!(
            site.request(Method::GET, "/assets/a.js", &fields)
                .await
                .unwrap()
                .status(),
            200
        );
    }
}

#[tokio::test]
async fn ranges_and_errors_keep_the_file_headers() {
    let site = Site::new();
    for (value, status, expected, range) in [
        ("bytes=2-4", 206, "234", "bytes 2-4/10"),
        ("bytes=7-", 206, "789", "bytes 7-9/10"),
        ("bytes=-2", 206, "89", "bytes 8-9/10"),
        ("bytes=1-3,0-0", 206, "0123", "bytes 0-3/10"),
        ("bytes=0-1,4-5", 200, "0123456789", ""),
        ("bytes=invalid", 200, "0123456789", ""),
        ("bytes=10-", 500, ERROR, "bytes */10"),
        ("bytes=-12", 500, ERROR, "bytes */10"),
    ] {
        let fields = [(RANGE, value)];
        let reply = site
            .request(Method::GET, "/assets/a.js", &fields)
            .await
            .unwrap();
        assert_eq!(reply.status(), status, "{value}");
        let h = reply.headers();
        assert_eq!(
            h.get(CONTENT_RANGE)
                .map(|v| v.to_str().unwrap())
                .unwrap_or(""),
            range
        );
        assert_eq!(h[CONTENT_LENGTH], expected.len().to_string());
        assert_eq!(h[ETAG], r#"W/"a-4d3""#);
        let head = site
            .request(Method::HEAD, "/assets/a.js", &fields)
            .await
            .unwrap();
        assert_eq!(head.headers(), h);
        assert!(bytes(head).await.is_empty());
        assert_eq!(bytes(reply).await, expected);
    }
    let reply = site
        .request(Method::GET, "/assets/a.js", &[(IF_MATCH, "\"bad\"")])
        .await
        .unwrap();
    assert_eq!(reply.status(), 500);
    assert!(!reply.headers().contains_key(CONTENT_RANGE));
}

#[tokio::test]
async fn partial_stream_survives_atomic_replace() {
    let site = Site::new();
    let path = site.files.root.join("large.png");
    let original: Vec<_> = (0..200_000).map(|n| (n % 251) as u8).collect();
    fs::write(&path, &original).unwrap();
    let reply = site
        .request(Method::GET, "/large.png", &[(RANGE, "bytes=1500-141000")])
        .await
        .unwrap();
    fs::rename(&path, site.files.root.join("old.png")).unwrap();
    fs::write(&path, "new").unwrap();
    assert_eq!(bytes(reply).await.as_ref(), &original[1500..=141000]);
    assert_eq!(bytes(site.get("/large.png").await).await, "new");
}

#[tokio::test]
async fn embed_requires_valid_sites_and_its_own_page() {
    let mut site = Site::new();
    for bad in [
        "",
        "*",
        "https://good.test http://bad.test",
        "https://a.org/",
        "https://-.test",
        "https://a.test:80",
        "https://A.test",
        "https://a.test;",
    ] {
        assert!(embed_policy(bad).is_none());
    }
    let files = Arc::get_mut(&mut site.files).unwrap();
    files.embed = embed_policy("https://a.test,https://b.test https://a.test");
    files.policy = CONTENT_SECURITY_POLICY_REPORT_ONLY;
    let backup = site.temp.join("backup");
    fs::rename(&site.files.root, &backup).unwrap();
    assert_eq!(site.get("/embed/reports").await.status(), 404);
    fs::rename(&backup, &site.files.root).unwrap();
    let missing = site.get("/embed/reports").await;
    assert_eq!(missing.status(), 404);
    assert_eq!(missing.headers()[CONTENT_SECURITY_POLICY_REPORT_ONLY], CSP);
    assert_eq!(bytes(missing).await, "Окно отчётов не собрано");
    fs::write(site.files.root.join(EMBED), "report").unwrap();
    let reply = site.get("/embed/reports/").await;
    let h = reply.headers();
    assert!(
        h[CONTENT_SECURITY_POLICY_REPORT_ONLY]
            .to_str()
            .unwrap()
            .ends_with("frame-ancestors https://a.test https://b.test")
    );
    assert_eq!(h[CACHE_CONTROL], "no-cache");
    assert!(!h.contains_key(CONTENT_SECURITY_POLICY));
    assert_eq!(bytes(reply).await, "report");
    for path in [
        "/embed-reports.html",
        "/embed/reports/x",
        "/embed%2Freports",
        "/",
    ] {
        assert_eq!(
            site.get(path).await.headers()[CONTENT_SECURITY_POLICY_REPORT_ONLY],
            CSP
        );
    }
}

#[tokio::test]
async fn only_connector_actions_and_api_leave_files() {
    let mut site = Site::new();
    Arc::get_mut(&mut site.files).unwrap().telegram = true;
    for (method, path, fields) in [
        (Method::GET, "/api/unknown", vec![]),
        (Method::GET, "/apiX", vec![(AUTHORIZATION, "Bearer x")]),
        (Method::GET, "/telegram/", vec![]),
        (Method::POST, "/telegram", vec![]),
        (Method::POST, "/telegram/", vec![]),
    ] {
        assert!(site.request(method, path, &fields).await.is_none());
    }
    // Тело чтению не мешает.
    assert!(
        site.request(Method::GET, "/", &[(CONTENT_LENGTH, "1")])
            .await
            .is_some()
    );
    let res = site
        .request(Method::GET, "/telegram", &[(ACCEPT, "text/html")])
        .await
        .unwrap();
    assert_eq!(res.status(), 302);
    assert_eq!(res.headers()[LOCATION], "/telegram/");
    assert_eq!(res.headers()[VARY], "Accept");
    assert_eq!(res.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(
        site.request(Method::HEAD, "/telegram/", &[])
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        site.request(Method::POST, "/assets/a.js", &[])
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        site.request(Method::OPTIONS, "/assets/a.js", &[])
            .await
            .unwrap()
            .headers()[ALLOW],
        "GET, HEAD"
    );
}

#[test]
fn embed_sites_like_node() {
    for (args, expected) in crate::node_answers::of("embedAncestors") {
        let policy = embed_policy(args[0].as_str().unwrap());
        let sites = policy.as_ref().map(|p| {
            let (_, sites) = p.to_str().unwrap().split_once("frame-ancestors ").unwrap();
            sites
        });
        assert_eq!(sites, expected.as_str(), "{args:?}");
    }
}
