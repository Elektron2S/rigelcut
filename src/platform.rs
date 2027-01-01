//! Desktop client for the RigelCut online platform.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::http::Response;
use url::{Host, Url};

use crate::model::{Project, config_path};

pub const DEFAULT_URL: &str = "https://www.rigelcut.com.br";
const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const PREVIEW_LIMIT: u64 = 4 * 1024 * 1024;
const FILE_LIMIT: u64 = 200 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: u64,
    pub username: String,
    pub is_admin: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Session {
    base_url: String,
    #[serde(flatten)]
    login: Login,
}

#[derive(Clone, Deserialize, Serialize)]
struct Login {
    token: String,
    expires_at: String,
    user: User,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Storage {
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Deserialize)]
pub struct Account {
    pub user: User,
    pub storage: Storage,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Metadata {
    pub title: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub material: Option<String>,
    pub license_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Model {
    pub id: u64,
    pub slug: String,
    #[serde(flatten)]
    pub metadata: Metadata,
    pub username: String,
    #[serde(default)]
    pub is_owner: bool,
    pub preview_url: Option<String>,
    #[serde(default)]
    pub download_count: u64,
    #[serde(default)]
    pub featured: bool,
    #[serde(default, alias = "likes")]
    pub like_count: u64,
    #[serde(default)]
    pub make_count: u64,
    #[serde(default)]
    pub detail_url: Option<String>,
    #[serde(default)]
    pub files: Vec<ModelFile>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelFile {
    pub id: u64,
    pub filename: String,
    pub download_url: String,
}

impl ModelFile {
    pub fn extension(&self) -> Result<&'static str, Error> {
        match Path::new(&self.filename)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("rcut") => Ok("rcut"),
            Some("svg") => Ok("svg"),
            Some("dxf") => Ok("dxf"),
            _ => Err(Error::UnsupportedFile),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Popular,
    Newest,
    Likes,
}

impl Sort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Popular => "popular",
            Self::Newest => "newest",
            Self::Likes => "likes",
        }
    }
}

#[derive(Clone, Default)]
pub struct Query {
    pub search: String,
    pub category: String,
    pub material: String,
    pub mine: bool,
    pub featured: bool,
    pub sort: Sort,
    pub page: u64,
}

#[derive(Debug, Deserialize)]
pub struct Page {
    #[serde(alias = "projects")]
    pub items: Vec<Model>,
    #[serde(default)]
    pub page: Option<u64>,
    #[serde(default, alias = "pages")]
    pub total_pages: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Listing {
    Page(Page),
    Array(Vec<Model>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Detail {
    Wrapped { project: Model },
    Model(Model),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Address,
    Network,
    InvalidResponse,
    Http(u16),
    SessionFile,
    File,
    UnsupportedFile,
    TooLarge,
}

pub struct Client {
    agent: ureq::Agent,
    base: Url,
    session: Option<Session>,
    session_path: Option<PathBuf>,
}

impl Client {
    pub fn open() -> Result<Self, Error> {
        Self::load(
            std::env::var("RIGELCUT_PLATFORM_URL").ok().as_deref(),
            config_path("platform_session.json"),
        )
    }

    fn load(override_url: Option<&str>, session_path: Option<PathBuf>) -> Result<Self, Error> {
        let mut session: Option<Session> = match session_path.as_deref().map(fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).ok(),
            Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => return Err(Error::SessionFile),
            _ => None,
        };
        let base = base_url(
            override_url
                .or_else(|| session.as_ref().map(|s| s.base_url.as_str()))
                .unwrap_or(DEFAULT_URL),
        )?;
        if session
            .as_ref()
            .is_some_and(|s| s.base_url != base.as_str())
        {
            session = None;
        }
        Ok(Self {
            agent: agent(),
            base,
            session,
            session_path,
        })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    pub fn user(&self) -> Option<&User> {
        self.session.as_ref().map(|s| &s.login.user)
    }

    pub fn set_base(&mut self, raw: &str) -> Result<(), Error> {
        let base = base_url(raw)?;
        if self.session.is_some() && base != self.base {
            return Err(Error::Address);
        }
        self.base = base;
        Ok(())
    }

    pub fn login(&mut self, username: &str, password: &str) -> Result<(), Error> {
        let body =
            serde_json::to_vec(&serde_json::json!({ "username": username, "password": password }))
                .map_err(|_| Error::InvalidResponse)?;
        let url = self.api(&["auth", "login"]);
        let login: Login = read_json(self.send(url, false, "application/json", &body, false)?)?;
        if login.token.is_empty() || login.expires_at.is_empty() {
            return Err(Error::InvalidResponse);
        }
        let session = Session {
            base_url: self.base.to_string(),
            login,
        };
        self.persist(&session)?;
        self.session = Some(session);
        Ok(())
    }

    pub fn me(&mut self) -> Result<Account, Error> {
        let url = self.api(&["auth", "me"]);
        read_json(self.get(url, true, false)?)
    }

    pub fn logout(&mut self) -> Result<(), Error> {
        let url = self.api(&["auth", "logout"]);
        let result = self.send(url, false, "", &[], true);
        self.clear_session()?;
        match result {
            Ok(_) | Err(Error::Http(401)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub fn projects(&mut self, query: &Query) -> Result<Page, Error> {
        if query.mine && self.user().is_none() {
            return Err(Error::Http(401));
        }
        let page = query.page.max(1);
        let mut url = self.api(&["projects"]);
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in [
                ("q", &query.search),
                ("category", &query.category),
                ("material", &query.material),
            ] {
                if !value.trim().is_empty() {
                    pairs.append_pair(key, value.trim());
                }
            }
            if query.mine {
                pairs.append_pair("mine", "1");
            }
            if query.featured {
                pairs.append_pair("featured", "1");
            }
            pairs.append_pair("sort", query.sort.as_str());
            pairs.append_pair("page", &page.to_string());
        }
        match read_json(self.get(url, true, false)?)? {
            Listing::Page(mut result) => {
                result.page.get_or_insert(page);
                Ok(result)
            }
            Listing::Array(items) => Ok(Page {
                items,
                page: Some(page),
                total_pages: Some(page),
            }),
        }
    }

    pub fn project(&mut self, slug: &str) -> Result<Model, Error> {
        let url = self.api(&["projects", slug]);
        match read_json(self.get(url, true, false)?)? {
            Detail::Wrapped { project } | Detail::Model(project) => Ok(project),
        }
    }

    pub fn download(&mut self, file: &ModelFile) -> Result<tempfile::NamedTempFile, Error> {
        let ext = file.extension()?;
        let url = asset_url(&self.base, &self.base, &file.download_url)?;
        let mut response = self.get(url, true, true)?;
        let mut file = tempfile::Builder::new()
            .suffix(&format!(".{ext}"))
            .tempfile()
            .map_err(|_| Error::File)?;
        let len = io::copy(
            &mut response.body_mut().as_reader().take(FILE_LIMIT + 1),
            file.as_file_mut(),
        )
        .map_err(|_| Error::File)?;
        if len > FILE_LIMIT {
            return Err(Error::TooLarge);
        }
        Ok(file)
    }

    pub fn publish(&mut self, metadata: &Metadata, project: &Project) -> Result<Model, Error> {
        if self.user().is_none() {
            return Err(Error::Http(401));
        }
        if metadata.title.trim().is_empty() {
            return Err(Error::InvalidResponse);
        }
        let files = [Upload {
            field: "files[]",
            name: "project.rcut".into(),
            mime: "application/json",
            bytes: serialize_project(project)?,
        }];
        let (content_type, body) = multipart(metadata, &files)?;
        let url = self.api(&["projects"]);
        match read_json(self.send(url, false, &content_type, &body, true)?)? {
            Detail::Wrapped { project } | Detail::Model(project) => Ok(project),
        }
    }

    pub fn update(
        &mut self,
        model: &Model,
        source_id: u64,
        metadata: &Metadata,
        project: &Project,
    ) -> Result<String, Error> {
        if self.user().is_none() {
            return Err(Error::Http(401));
        }
        if !model.is_owner {
            return Err(Error::Http(403));
        }
        let source = model
            .files
            .iter()
            .find(|file| file.id == source_id)
            .ok_or(Error::InvalidResponse)?;
        let mut name = if source.extension()? == "rcut" {
            source.filename.clone()
        } else {
            "project.rcut".into()
        };
        let mut suffix = 1;
        while model
            .files
            .iter()
            .any(|file| file.id != source_id && file.filename.eq_ignore_ascii_case(&name))
        {
            name = format!("project-{suffix}.rcut");
            suffix += 1;
        }
        let bytes = serialize_project(project)?;
        let mut remaining = FILE_LIMIT - bytes.len() as u64;
        let mut files = vec![Upload {
            field: "files[]",
            name: name.clone(),
            mime: "application/json",
            bytes,
        }];
        for file in model.files.iter().filter(|file| file.id != source_id) {
            let mime = match file.extension()? {
                "rcut" => "application/json",
                "svg" => "image/svg+xml",
                _ => "application/dxf",
            };
            let url = asset_url(&self.base, &self.base, &file.download_url)?;
            let bytes = self.read_asset(url, remaining)?;
            remaining -= bytes.len() as u64;
            files.push(Upload {
                field: "files[]",
                name: file.filename.clone(),
                mime,
                bytes,
            });
        }
        if let Some(raw) = &model.preview_url {
            let url = asset_url(&self.base, &self.base, raw)?;
            let bytes = self.read_asset(url, PREVIEW_LIMIT.min(remaining))?;
            let (name, mime) = match image::guess_format(&bytes) {
                Ok(image::ImageFormat::Png) => ("preview.png", "image/png"),
                Ok(image::ImageFormat::Jpeg) => ("preview.jpg", "image/jpeg"),
                Ok(image::ImageFormat::WebP) => ("preview.webp", "image/webp"),
                Ok(image::ImageFormat::Gif) => ("preview.gif", "image/gif"),
                _ => return Err(Error::UnsupportedFile),
            };
            files.push(Upload {
                field: "preview",
                name: name.into(),
                mime,
                bytes,
            });
        }
        let (content_type, body) = multipart(metadata, &files)?;
        let url = self.api(&["projects", &model.slug]);
        self.send(url, true, &content_type, &body, true)?;
        Ok(name)
    }

    fn read_asset(&mut self, url: Url, limit: u64) -> Result<Vec<u8>, Error> {
        self.get(url, true, true)?
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(network_error)
    }

    fn api(&self, parts: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("validated base URL")
            .clear()
            .extend(["api", "v1"])
            .extend(parts);
        url
    }

    fn persist(&self, session: &Session) -> Result<(), Error> {
        let path = self.session_path.as_deref().ok_or(Error::SessionFile)?;
        let parent = path.parent().ok_or(Error::SessionFile)?;
        fs::create_dir_all(parent).map_err(|_| Error::SessionFile)?;
        // NamedTempFile creates private (0600 on Unix) files, including before the rename.
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::SessionFile)?;
        serde_json::to_writer(temp.as_file_mut(), session).map_err(|_| Error::SessionFile)?;
        temp.persist(path).map_err(|_| Error::SessionFile)?;
        Ok(())
    }

    fn clear_session(&mut self) -> Result<(), Error> {
        if let (Some(_), Some(path)) = (self.session.take(), &self.session_path) {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(Error::SessionFile),
            }
        }
        Ok(())
    }

    fn get(
        &mut self,
        mut url: Url,
        auth: bool,
        redirects: bool,
    ) -> Result<Response<ureq::Body>, Error> {
        for _ in 0..=5 {
            let token = self.token(&url, auth);
            let mut request = self.agent.get(url.as_str());
            if let Some(token) = &token {
                request = request.header("Authorization", token);
            }
            let response = request.call().map_err(network_error)?;
            if redirects && matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get("Location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or(Error::InvalidResponse)?;
                url = asset_url(&self.base, &url, location)?;
                continue;
            }
            return self.check(response, token.is_some());
        }
        Err(Error::InvalidResponse)
    }

    fn send(
        &mut self,
        url: Url,
        update: bool,
        content_type: &str,
        body: &[u8],
        auth: bool,
    ) -> Result<Response<ureq::Body>, Error> {
        let token = self.token(&url, auth);
        let mut request = if update {
            self.agent.put(url.as_str())
        } else {
            self.agent.post(url.as_str())
        };
        if let Some(token) = &token {
            request = request.header("Authorization", token);
        }
        if !content_type.is_empty() {
            request = request.header("Content-Type", content_type);
        }
        let response = request.send(body).map_err(network_error)?;
        self.check(response, token.is_some())
    }

    fn check(
        &mut self,
        response: Response<ureq::Body>,
        authenticated: bool,
    ) -> Result<Response<ureq::Body>, Error> {
        if response.status().is_success() {
            return Ok(response);
        }
        let code = response.status().as_u16();
        if code == 401 && authenticated {
            self.clear_session()?;
        }
        Err(Error::Http(code))
    }

    fn token(&self, url: &Url, auth: bool) -> Option<String> {
        let session = self.session.as_ref()?;
        (auth && url.origin() == self.base.origin())
            .then(|| format!("Bearer {}", session.login.token))
    }
}

pub fn preview(base: Url, raw: &str) -> Result<Vec<u8>, Error> {
    let url = asset_url(&base, &base, raw)?;
    let mut client = Client {
        agent: agent(),
        base,
        session: None,
        session_path: None,
    };
    client
        .get(url, false, true)?
        .body_mut()
        .with_config()
        .limit(PREVIEW_LIMIT)
        .read_to_vec()
        .map_err(network_error)
}

fn base_url(raw: &str) -> Result<Url, Error> {
    let url = Url::parse(raw.trim()).map_err(|_| Error::Address)?;
    let loopback = matches!(url.host(), Some(Host::Domain("localhost")))
        || matches!(url.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(Host::Ipv6(ip)) if ip.is_loopback());
    if !(web_url(&url) && (url.scheme() == "https" || url.scheme() == "http" && loopback))
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Address);
    }
    Ok(url)
}

fn web_url(url: &Url) -> bool {
    url.has_host() && url.username().is_empty() && url.password().is_none()
}

fn asset_url(base: &Url, from: &Url, location: &str) -> Result<Url, Error> {
    let mut url = from.join(location).map_err(|_| Error::Address)?;
    if !web_url(&url) || (url.origin() != base.origin() && url.scheme() != "https") {
        return Err(Error::Address);
    }
    url.set_fragment(None);
    Ok(url)
}

fn agent() -> ureq::Agent {
    #[allow(
        deprecated,
        reason = "ring builds on all supported installers without requiring CMake"
    )]
    let provider = rustls::crypto::ring::default_provider();
    ureq::config::Config::builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(45)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(provider))
                .build(),
        )
        .build()
        .into()
}

fn network_error(error: ureq::Error) -> Error {
    match error {
        ureq::Error::BodyExceedsLimit(_) => Error::TooLarge,
        _ => Error::Network,
    }
}

fn read_json<T: DeserializeOwned>(mut response: Response<ureq::Body>) -> Result<T, Error> {
    let bytes = response
        .body_mut()
        .with_config()
        .limit(JSON_LIMIT)
        .read_to_vec()
        .map_err(network_error)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)
}

fn serialize_project(project: &Project) -> Result<Vec<u8>, Error> {
    let mut project = project.clone();
    project.linked_file = None;
    project.linked_file_stamp = None;
    project.linked_source_ids.clear();
    for object in &mut project.objects {
        object.link_base = None;
    }
    let bytes = serde_json::to_vec(&project).map_err(|_| Error::File)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(Error::TooLarge);
    }
    Ok(bytes)
}

struct Upload {
    field: &'static str,
    name: String,
    mime: &'static str,
    bytes: Vec<u8>,
}

fn multipart(metadata: &Metadata, files: &[Upload]) -> Result<(String, Vec<u8>), Error> {
    if files.iter().any(|file| {
        file.name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '"'))
    }) {
        return Err(Error::UnsupportedFile);
    }
    let fields = [
        ("title", metadata.title.as_str()),
        (
            "description",
            metadata.description.as_deref().unwrap_or_default(),
        ),
        ("category", metadata.category.as_deref().unwrap_or_default()),
        ("material", metadata.material.as_deref().unwrap_or_default()),
        (
            "license_type",
            metadata.license_type.as_deref().unwrap_or_default(),
        ),
    ];
    let boundary = (0..)
        .map(|n| format!("RigelCutBoundary{n}"))
        .find(|candidate| {
            fields
                .iter()
                .all(|(_, value)| !value.contains(candidate.as_str()))
                && files.iter().all(|file| {
                    !file
                        .bytes
                        .windows(candidate.len())
                        .any(|chunk| chunk == candidate.as_bytes())
                })
        })
        .expect("finite multipart content");
    let mut body = Vec::with_capacity(files.iter().map(|f| f.bytes.len()).sum::<usize>() + 1024);
    for (name, value) in fields {
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .expect("writing to memory");
    }
    for file in files {
        write!(body, "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n", file.field, file.name, file.mime).expect("writing to memory");
        body.extend_from_slice(&file.bytes);
        body.extend_from_slice(b"\r\n");
    }
    write!(body, "--{boundary}--\r\n").expect("writing to memory");
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    const LOGIN: &str = r#"{"token":"mock-token","expires_at":"2027-01-01T00:00:00Z","user":{"id":1,"username":"maker","is_admin":false}}"#;
    const MODEL: &str = r#"{"id":7,"slug":"laser box","title":"Box","description":null,"category":"boxes","material":"plywood","license_type":"CC0","username":"maker","is_owner":true,"download_count":3,"preview_url":"/thumb.png","files":[{"id":8,"filename":"box.svg","download_url":"/box.svg"},{"id":9,"filename":"drawing.dxf","download_url":"/drawing.dxf"}]}"#;

    struct Request {
        head: String,
        body: Vec<u8>,
    }

    fn server(responses: Vec<(u16, &str, Vec<u8>)>) -> (String, JoinHandle<Vec<Request>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let responses: Vec<_> = responses
            .into_iter()
            .map(|(code, headers, body)| (code, headers.to_owned(), body))
            .collect();
        let worker = thread::spawn(move || {
            responses.into_iter().map(|(status, headers, body)| {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut head = String::new();
                loop {
                    let bytes = reader.read_line(&mut head).unwrap();
                    assert_ne!(bytes, 0);
                    if head.ends_with("\r\n\r\n") {
                        break;
                    }
                }
                let len = head.lines().filter_map(|line| line.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                    .map_or(0, |(_, value)| value.trim().parse().unwrap());
                let mut request_body = vec![0; len];
                reader.read_exact(&mut request_body).unwrap();
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
                Request { head, body: request_body }
            }).collect()
        });
        (base, worker)
    }

    fn ok(body: &str) -> (u16, &'static str, Vec<u8>) {
        (200, "", body.as_bytes().to_vec())
    }

    #[test]
    fn account_round_trip_persists_private_scoped_credentials_and_clears_on_logout() {
        let (base, worker) = server(vec![
            ok(LOGIN),
            ok(
                r#"{"user":{"id":1,"username":"maker","is_admin":false},"storage":{"used_bytes":123,"limit_bytes":200000000}}"#,
            ),
            (204, "", vec![]),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut client = Client::load(Some(&base), Some(path.clone())).unwrap();
        client.login("maker", "test-password").unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("expires_at") && !contents.contains("test-password"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(
            Client::load(Some(DEFAULT_URL), Some(path.clone()))
                .unwrap()
                .user()
                .is_none()
        );
        let mut resumed = Client::load(None, Some(path.clone())).unwrap();
        assert_eq!(resumed.user().unwrap().username, "maker");
        assert_eq!(resumed.me().unwrap().storage.used_bytes, 123);
        resumed.logout().unwrap();
        assert!(resumed.user().is_none() && !path.exists());
        let requests = worker.join().unwrap();
        assert!(requests[0].head.starts_with("POST /api/v1/auth/login "));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&requests[0].body).unwrap()["username"],
            "maker"
        );
        assert!(requests[1].head.starts_with("GET /api/v1/auth/me "));
        assert!(requests[2].head.starts_with("POST /api/v1/auth/logout "));
        assert!(requests[1..].iter().all(|r| {
            r.head
                .to_ascii_lowercase()
                .contains("authorization: bearer mock-token")
        }));
    }

    #[test]
    fn lists_wrapped_or_empty_models_and_resolves_detail_download_and_preview() {
        let (base, worker) = server(vec![
            ok(LOGIN),
            ok(&format!(r#"{{"projects":[{MODEL}],"page":2,"pages":3}}"#)),
            ok(&format!(r#"{{"project":{MODEL}}}"#)),
            (302, "Location: /final.svg\r\n", vec![]),
            ok("<svg/>"),
            ok("image"),
            ok("[]"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut client = Client::load(Some(&base), Some(dir.path().join("session.json"))).unwrap();
        let query = Query {
            search: "laser & box".into(),
            category: "boxes".into(),
            material: "plywood".into(),
            mine: true,
            page: 2,
            ..Query::default()
        };
        assert_eq!(client.projects(&query).unwrap_err(), Error::Http(401));
        client.login("maker", "pw").unwrap();
        let page = client.projects(&query).unwrap();
        assert_eq!(page.total_pages, Some(3));
        let model = client.project(&page.items[0].slug).unwrap();
        let file = client.download(&model.files[0]).unwrap();
        assert_eq!(file.path().extension().unwrap(), "svg");
        assert_eq!(fs::read(file.path()).unwrap(), b"<svg/>");
        let path = file.path().to_path_buf();
        drop(file);
        assert!(!path.exists());
        assert_eq!(
            preview(client.base().clone(), model.preview_url.as_deref().unwrap()).unwrap(),
            b"image"
        );
        assert!(client.projects(&Query::default()).unwrap().items.is_empty());
        let requests = worker.join().unwrap();
        assert!(requests[1].head.starts_with(
            "GET /api/v1/projects?q=laser+%26+box&category=boxes&material=plywood&mine=1&sort=popular&page=2 "
        ));
        assert!(
            requests[2]
                .head
                .starts_with("GET /api/v1/projects/laser%20box ")
        );
        assert!(
            requests[4]
                .head
                .to_ascii_lowercase()
                .contains("authorization: bearer mock-token")
        );
    }

    #[test]
    fn lists_featured_and_sorted_models_with_engagement_counts() {
        let with_counts = MODEL.replacen(
            '{',
            r#"{"featured":true,"like_count":12,"make_count":5,"detail_url":"/models/laser-box","#,
            1,
        );
        let with_likes = with_counts.replace("like_count", "likes");
        let (base, worker) = server(vec![
            ok(&format!("[{with_counts}]")),
            ok(&format!("[{with_likes}]")),
            ok(&format!("[{MODEL}]")),
        ]);
        let mut client = Client::load(Some(&base), None).unwrap();
        for (sort, featured) in [
            (Sort::Popular, true),
            (Sort::Newest, true),
            (Sort::Likes, false),
        ] {
            let page = client
                .projects(&Query {
                    featured,
                    sort,
                    ..Query::default()
                })
                .unwrap();
            let model = &page.items[0];
            assert_eq!(model.featured, featured);
            assert_eq!(model.like_count, if featured { 12 } else { 0 });
            assert_eq!(model.make_count, if featured { 5 } else { 0 });
            assert_eq!(
                model.detail_url.as_deref(),
                featured.then_some("/models/laser-box")
            );
        }
        let requests = worker.join().unwrap();
        for (request, query) in requests.iter().zip([
            "featured=1&sort=popular",
            "featured=1&sort=newest",
            "sort=likes",
        ]) {
            assert!(
                request
                    .head
                    .starts_with(&format!("GET /api/v1/projects?{query}&page=1 "))
            );
        }
    }

    #[test]
    fn publishes_current_project_and_requires_authentication_and_a_title() {
        let wrapped = format!(r#"{{"project":{MODEL}}}"#);
        let (base, worker) = server(vec![
            ok(LOGIN),
            (201, "", wrapped.into_bytes()),
            (201, "", MODEL.as_bytes().to_vec()),
            (401, "", vec![]),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut client = Client::load(Some(&base), Some(dir.path().join("session.json"))).unwrap();
        let project = Project {
            linked_file: Some(PathBuf::from("/private/local/art.svg")),
            ..Project::default()
        };
        let mut metadata = Metadata {
            title: "Box".into(),
            ..Metadata::default()
        };
        assert_eq!(
            client.publish(&metadata, &project).unwrap_err(),
            Error::Http(401)
        );
        client.login("maker", "pw").unwrap();
        assert_eq!(
            client.publish(&metadata, &project).unwrap().slug,
            "laser box"
        );
        assert_eq!(client.publish(&metadata, &project).unwrap().id, 7);
        metadata.title = "  ".into();
        assert_eq!(
            client.publish(&metadata, &project).unwrap_err(),
            Error::InvalidResponse
        );
        metadata.title = "Box".into();
        assert_eq!(
            client.publish(&metadata, &project).unwrap_err(),
            Error::Http(401)
        );
        assert!(client.user().is_none());
        let requests = worker.join().unwrap();
        let request = &requests[1];
        assert!(request.head.starts_with("POST /api/v1/projects "));
        let head = request.head.to_ascii_lowercase();
        assert!(head.contains("authorization: bearer mock-token"));
        assert!(head.contains("content-type: multipart/form-data; boundary="));
        let body = std::str::from_utf8(&request.body).unwrap();
        assert!(body.contains("name=\"title\"\r\n\r\nBox\r\n"));
        let (_, file) = body
            .split_once("name=\"files[]\"; filename=\"project.rcut\"\r\nContent-Type: application/json\r\n\r\n")
            .unwrap();
        let (file, _) = file.split_once("\r\n").unwrap();
        let uploaded: Project = serde_json::from_str(file).unwrap();
        assert!(uploaded.linked_file.is_none());
        assert!(!body.contains("/private/local/art.svg"));
    }

    #[test]
    fn update_preserves_other_assets_and_reports_quota_and_session_errors() {
        let png_header = b"\x89PNG\r\n\x1a\n".to_vec();
        let (base, worker) = server(vec![
            ok(LOGIN),
            ok("dxf contents"),
            (200, "", png_header.clone()),
            (204, "", vec![]),
            ok("dxf contents"),
            (200, "", png_header),
            (413, "", vec![]),
            (401, "", vec![]),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut client = Client::load(Some(&base), Some(path.clone())).unwrap();
        client.login("maker", "pw").unwrap();
        let model: Model = serde_json::from_str(MODEL).unwrap();
        let mut project = Project {
            linked_file: Some(PathBuf::from("/private/local/art.svg")),
            ..Project::default()
        };
        let mut metadata = model.metadata.clone();
        metadata.title = "RigelCutBoundary0".into();
        client.update(&model, 8, &metadata, &project).unwrap();
        project.linked_file = None;
        assert_eq!(
            client.update(&model, 8, &metadata, &project),
            Err(Error::Http(413))
        );
        assert!(matches!(client.me(), Err(Error::Http(401))));
        assert!(client.user().is_none() && !path.exists());
        let requests = worker.join().unwrap();
        assert!(
            requests[3]
                .head
                .starts_with("PUT /api/v1/projects/laser%20box ")
        );
        assert!(
            requests[3]
                .head
                .to_ascii_lowercase()
                .contains("multipart/form-data; boundary=rigelcutboundary1")
        );
        let body = String::from_utf8_lossy(&requests[3].body);
        for content in [
            "name=\"title\"",
            "name=\"description\"",
            "name=\"category\"",
            "name=\"material\"",
            "name=\"license_type\"",
            "name=\"files[]\"; filename=\"project.rcut\"",
            "filename=\"drawing.dxf\"",
            "dxf contents",
            "name=\"preview\"; filename=\"preview.png\"",
        ] {
            assert!(body.contains(content), "{content}");
        }
        assert!(!body.contains("/private/local/art.svg"));
    }

    #[test]
    fn rejects_invalid_addresses_and_never_attaches_bearer_to_other_origins() {
        for raw in [
            "http://rigelcut.com.br",
            "https://user@example.com/",
            "https://example.com/api",
            "file:///etc/hosts",
        ] {
            assert_eq!(base_url(raw), Err(Error::Address));
        }
        let (base, worker) = server(vec![
            ok(LOGIN),
            ok("{broken"),
            (302, "Location: http://localhost:9/\r\n", vec![]),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut client = Client::load(Some(&base), Some(dir.path().join("session.json"))).unwrap();
        client.login("maker", "pw").unwrap();
        assert!(
            client
                .token(&Url::parse("https://other.example/asset").unwrap(), true)
                .is_none()
        );
        assert_eq!(
            client.projects(&Query::default()).unwrap_err(),
            Error::InvalidResponse
        );
        let mut file = ModelFile {
            id: 1,
            filename: "unsupported.exe".into(),
            download_url: "/file".into(),
        };
        assert_eq!(client.download(&file).unwrap_err(), Error::UnsupportedFile);
        file.filename = "file.rcut".into();
        assert_eq!(client.download(&file).unwrap_err(), Error::Address);
        worker.join().unwrap();
    }
}
