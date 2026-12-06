//! Google Drive integration and the Linux desktop Secret Service.
//!
//! OAuth uses the system browser, PKCE and a bounded IPv4 loopback callback.
//! Publisher credentials are embedded at build time; users never edit OAuth config.
//! Protocol reference: https://developers.google.com/identity/protocols/oauth2/native-app

use crate::{ChangesPage, CredentialStore, Credentials, DeletionRemote, Drive, Entry, EntryAccess, Identity, MetadataChange, NameMetadata, Page, ProviderError, RemoteFile, SharedDrive, SharedDrivesPage, ShortcutDetails, UploadRequest};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::HashMap,
    io::{Read, Write},
    path::Path,
    pin::Pin,
    process::{Command as ProcessCommand, Stdio},
    sync::{Mutex, mpsc},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    process::Command as AsyncCommand,
};
use tokio_util::{io::ReaderStream, sync::CancellationToken};
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DRIVE_URL: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_V2_URL: &str = "https://www.googleapis.com/drive/v2";
const NAME_FIELDS_V2: &str = "id,title,mimeType,parents(id),modifiedDate,fileSize,version,etag,labels(trashed),sha256Checksum,md5Checksum,shortcutDetails(targetId,targetMimeType,targetResourceKey),capabilities(canRename,canDownload)";
const UPLOAD_V2_URL: &str = "https://www.googleapis.com/upload/drive/v2";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(2);
const KEYRING_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CALLBACK: usize = 16 * 1024;
const MAX_TOKEN_RESPONSE: usize = 64 * 1024;
const MAX_METADATA_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_SECRET: usize = 16 * 1024;
const UPLOAD_URL: &str = "https://www.googleapis.com/upload/drive/v3";
const UPLOAD_CHUNK: usize = 8 * 1024 * 1024;
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const FILE_FIELDS: &str = "id,name,mimeType,parents,modifiedTime,size,version,trashed,sha256Checksum,md5Checksum,shortcutDetails(targetId,targetMimeType,targetResourceKey),sharedWithMeTime,owners(displayName,emailAddress),capabilities(canEdit,canModifyContent,canAddChildren)";
const REMOTE_FIELDS: &str = FILE_FIELDS;
const REMOTE_V2_FIELDS: &str = "id,title,mimeType,parents(id),modifiedDate,fileSize,version,labels(trashed),etag,sha256Checksum,md5Checksum,shortcutDetails(targetId,targetMimeType,targetResourceKey),driveId,capabilities(canEdit,canModifyContent,canAddChildren,canRename,canDelete,canMoveItemWithinDrive,canMoveItemOutOfDrive)";

/// Opt-in, task-scoped benchmark counters. No URLs, identities or credentials
/// are retained. Bytes describe HTTP payloads, never TLS/IP wire traffic.
#[derive(Clone, Default, serde::Serialize)]
pub struct HttpCounters {
    pub drive_requests: u64,
    pub token_requests: u64,
    pub request_known_payload_bytes: u64,
    pub request_streaming_bodies: u64,
    pub response_consumed_payload_bytes: u64,
    pub transport_failures: u64,
    pub throttled_responses: u64,
    pub denied_responses: u64,
    pub unavailable_responses: u64,
}
tokio::task_local! { static HTTP_COUNTERS: std::sync::Arc<Mutex<HttpCounters>>; }
fn count_http(update: impl FnOnce(&mut HttpCounters)) {
    let _ = HTTP_COUNTERS.try_with(|counters| update(&mut counters.lock().unwrap()));
}
/// Measure requests in this future; spawned tasks require their own scope.
pub async fn measured_http<T>(future: impl Future<Output = T>) -> (T, HttpCounters) {
    let counters = std::sync::Arc::new(Mutex::new(HttpCounters::default()));
    let result = HTTP_COUNTERS.scope(counters.clone(), future).await;
    let measured = counters.lock().unwrap().clone();
    (result, measured)
}

trait PolicySend {
    async fn policy_send(self) -> Result<Response, ProviderError>;
}

impl PolicySend for reqwest::RequestBuilder {
    async fn policy_send(self) -> Result<Response, ProviderError> {
        crate::engine::provider_request_allowed().await?;
        // Build once: inspecting the request does not copy a streaming body.
        let (client, request) = self.build_split();
        let request = request.map_err(|_| ProviderError::InvalidResponse)?;
        count_http(|counters| {
            if request.url().host_str() == Some("oauth2.googleapis.com") { counters.token_requests += 1; }
            else { counters.drive_requests += 1; }
            if let Some(body) = request.body() {
                if let Some(bytes) = body.as_bytes() { counters.request_known_payload_bytes += bytes.len() as u64; }
                else { counters.request_streaming_bodies += 1; }
            }
        });
        let response = client.execute(request).await.map_err(|_| {
            count_http(|counters| counters.transport_failures += 1);
            ProviderError::Unavailable
        })?;
        count_http(|counters| {
            if response.status() == StatusCode::TOO_MANY_REQUESTS { counters.throttled_responses += 1; }
            if matches!(response.status(), StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) { counters.denied_responses += 1; }
            if response.status().is_server_error() { counters.unavailable_responses += 1; }
        });
        Ok(response)
    }
}

pub struct Google {
    client: Client,
    drive_v2_url: Cow<'static, str>,
    upload_client: Client,
    upload_idle_timeout: Duration,
    client_id: Option<&'static str>,
    client_secret: Option<&'static str>,
    // Refresh-token fingerprints keep resource keys account-local across token renewal.
    resource_keys: Mutex<HashMap<[u8; 32], HashMap<String, String>>>,
    #[cfg(test)]
    endpoint: Option<String>,
}

impl Google {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self { resource_keys: Mutex::new(HashMap::new()), client: Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(30))
            .https_only(true)
            .build()?, drive_v2_url: DRIVE_V2_URL.into(),
        upload_client: Self::upload_client_builder().https_only(true).build()?,
        upload_idle_timeout: UPLOAD_IDLE_TIMEOUT,
        client_id: option_env!("SYNCJETTY_GOOGLE_CLIENT_ID").filter(|id| !id.trim().is_empty()),
        client_secret: option_env!("SYNCJETTY_GOOGLE_CLIENT_SECRET")
            .filter(|secret| !secret.is_empty()),
        #[cfg(test)]
        endpoint: None, })
    }

    fn upload_client_builder() -> reqwest::ClientBuilder {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            // A read timeout also covers waiting for response headers while
            // sending the body, so healthy streaming uploads need their own client.
            .timeout(Duration::from_secs(24 * 60 * 60))
    }

    fn drive_url(&self) -> &str {
        #[cfg(test)]
        if let Some(endpoint) = &self.endpoint { return endpoint; }
        DRIVE_URL
    }

    fn upload_url(&self) -> &str {
        #[cfg(test)]
        if let Some(endpoint) = &self.endpoint { return endpoint; }
        UPLOAD_URL
    }

    #[cfg(test)]
    pub(crate) fn controlled_http(endpoint: String) -> Self {
        Self { resource_keys: Mutex::new(HashMap::new()), client: Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(2)).build().unwrap(), upload_client: Self::upload_client_builder().no_proxy().build().unwrap(),
        upload_idle_timeout: UPLOAD_IDLE_TIMEOUT,
        drive_v2_url: endpoint.clone().into(), endpoint: Some(endpoint),
        client_id: None, client_secret: None, }
    }

    fn metadata_url(&self) -> &str {
        #[cfg(test)]
        if let Some(endpoint) = &self.endpoint { return endpoint; }
        DRIVE_V2_URL
    }

    fn update_url(&self) -> &str {
        #[cfg(test)]
        if let Some(endpoint) = &self.endpoint { return endpoint; }
        UPLOAD_V2_URL
    }

    async fn current_file(&self, credentials: &Credentials, id: &str) -> Result<DriveFile, ProviderError> {
        self.current_file_with_key(credentials, id, None).await
    }

    async fn current_file_with_key(&self, credentials: &Credentials, id: &str, key: Option<&str>) -> Result<DriveFile, ProviderError> {
        if credentials.access_token.is_empty() { return Err(ProviderError::Unauthorized); }
        if !valid_id(id) { return Err(ProviderError::InvalidResponse); }
        let mut request = self.client.get(format!("{}/files/{id}", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", FILE_FIELDS), ("supportsAllDrives", "true")]);
        request = if let Some(key) = key {
            request.header("X-Goog-Drive-Resource-Keys", format!("{id}/{key}"))
        } else {
            self.resource_request(request, credentials, &[id])
        };
        let response = request.policy_send().await?;
        let file: DriveFile = metadata_json(response).await?;
        if file.id != id || !file.valid() { return Err(ProviderError::InvalidResponse); }
        Ok(file)
    }

    fn credential_scope(credentials: &Credentials) -> [u8; 32] {
        let mut digest = Sha256::new();
        if credentials.refresh_token.is_empty() {
            digest.update(b"access:");
            digest.update(credentials.access_token.as_bytes());
        } else {
            digest.update(b"refresh:");
            digest.update(credentials.refresh_token.as_bytes());
        }
        digest.finalize().into()
    }

    fn resource_request(&self, request: reqwest::RequestBuilder, credentials: &Credentials, ids: &[&str]) -> reqwest::RequestBuilder {
        let keys = self.resource_keys.lock().expect("resource-key cache poisoned");
        let Some(keys) = keys.get(&Self::credential_scope(credentials)) else { return request; };
        let mut header = String::new();
        for id in ids {
            if let Some(key) = keys.get(*id) {
                if !header.is_empty() { header.push(','); }
                header.push_str(id);
                header.push('/');
                header.push_str(key);
            }
        }
        if header.is_empty() { request } else { request.header("X-Goog-Drive-Resource-Keys", header) }
    }

    fn client_id(&self) -> Result<&'static str, ProviderError> {
        self.client_id.ok_or_else(|| {
            ProviderError::Configuration(
                "This Syncjetty build is not provisioned for Google sign-in. Obtain a publisher-provisioned release; the publisher must enable Drive, configure consent and embed a Desktop OAuth client. No user configuration file is required.".into(),
            )
        })
    }

    async fn authorize_inner(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(Identity, Credentials), ProviderError> {
        let client_id = self.client_id()?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| ProviderError::Configuration("Cannot open the local Google sign-in callback. Allow loopback networking and retry.".into()))?;
        let address = listener.local_addr().map_err(|_| ProviderError::Unavailable)?;
        let redirect = format!("http://{address}/oauth2/callback");
        let verifier = random_token()?;
        let state = random_token()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut authorization = Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
            .map_err(|_| ProviderError::InvalidResponse)?;
        authorization.query_pairs_mut().extend_pairs([
            ("client_id", client_id),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("scope", DRIVE_SCOPE),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("access_type", "offline"),
            ("prompt", "consent select_account"),
        ]);
        let mut browser = AsyncCommand::new("xdg-open")
            .arg(authorization.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| browser_error())?;
        let host = address.to_string();
        let callback = receive_callback(&listener, &host, &state);
        tokio::pin!(callback);
        // xdg-open may exit immediately or stay alive until its browser exits.
        // Neither case should prevent receiving the redirect.
        let code = tokio::select! {
            result = &mut callback => result?,
            result = browser.wait() => {
                if !result.map_err(|_| browser_error())?.success() {
                    return Err(browser_error());
                }
                callback.await?
            }
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
        };
        let mut form = vec![
            ("client_id", client_id),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
        ];
        if let Some(secret) = self.client_secret {
            form.push(("client_secret", secret));
        }
        let response = self.client.post(TOKEN_URL).form(&form).policy_send().await?;
        let token = decode_token(response).await?;
        let credentials = token.credentials(None)?;
        let identity = self.identity(&credentials).await?;
        Ok((identity, credentials))
    }

    async fn identity(&self, credentials: &Credentials) -> Result<Identity, ProviderError> {
        let about = self.client.get(format!("{DRIVE_URL}/about"))
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", "user(permissionId,emailAddress,displayName)")])
            .policy_send().await?;
        let about: About = metadata_json(about).await?;
        let root = self.client.get(format!("{DRIVE_URL}/files/root"))
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", "id,mimeType"), ("supportsAllDrives", "true")])
            .policy_send().await?;
        let root: Root = metadata_json(root).await?;
        if !valid_id(&about.user.permission_id) || !valid_id(&root.id)
            || about.user.email_address.is_empty() || about.user.display_name.is_empty()
            || root.mime_type != "application/vnd.google-apps.folder"
        {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(Identity {
            id: about.user.permission_id,
            email: about.user.email_address,
            name: about.user.display_name,
            root_id: root.id,
        })
    }

    async fn content_metadata(&self, credentials: &Credentials, entry: &Entry) -> Result<ContentMetadata, ProviderError> {
        let response = self.resource_request(self.client.get(format!("{}/files/{}", self.drive_url(), entry.id)), credentials, &[&entry.id])
            .bearer_auth(&credentials.access_token)
            .query(&[
                ("fields", "id,mimeType,version,size,sha256Checksum,trashed,capabilities(canDownload)"),
                ("supportsAllDrives", "true"),
            ])
            .policy_send().await?;
        let metadata: ContentMetadata = metadata_json(response).await?;
        metadata.verify(entry)?;
        Ok(metadata)
    }

    async fn remote_metadata(&self, credentials: &Credentials, entry_id: &str) -> Result<InspectedFile, ProviderError> {
        self.remote_metadata_with_trash(credentials, entry_id, false).await
    }

    async fn remote_metadata_with_trash(&self, credentials: &Credentials, entry_id: &str, allow_trashed: bool) -> Result<InspectedFile, ProviderError> {
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        if !valid_id(entry_id) {
            return Err(ProviderError::InvalidResponse);
        }
        let response = self.resource_request(self.client.get(format!("{}/files/{entry_id}", self.metadata_url())), credentials, &[entry_id])
            .bearer_auth(&credentials.access_token)
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .query(&[("fields", REMOTE_V2_FIELDS), ("supportsAllDrives", "true")])
            .policy_send().await?;
        inspected_response_with_trash(response, entry_id, allow_trashed).await
    }

    async fn completed_upload(&self, credentials: &Credentials, response: Response, request: &UploadRequest,
        checksum: Option<&[u8]>) -> Result<RemoteFile, ProviderError>
    {
        let response = check_drive_response(response).await?;
        if !matches!(response.status(), StatusCode::OK | StatusCode::CREATED) {
            return Err(ProviderError::InvalidResponse);
        }
        // v3 creates have no resource ETag. Pair a fresh v2 resource's ETag
        // with that same resource's metadata, only at the completed version.
        let inspected = if request.expected_revision.is_some() {
            let metadata: V2Metadata = serde_json::from_slice(&bounded_body(response, MAX_METADATA_RESPONSE).await?)
                .map_err(|_| ProviderError::InvalidResponse)?;
            metadata.into_inspected(&request.entry.id)?
        } else {
            let metadata: InspectedMetadata = serde_json::from_slice(&bounded_body(response, MAX_METADATA_RESPONSE).await?)
                .map_err(|_| ProviderError::InvalidResponse)?;
            if metadata.file.id != request.entry.id || metadata.file.trashed
                || metadata.file.version.as_deref().is_none_or(|version| !decimal(version))
            {
                return Err(ProviderError::InvalidResponse);
            }
            let inspected = self.remote_metadata(credentials, &request.entry.id).await?;
            if inspected.remote.entry.version != metadata.file.version {
                return Err(ProviderError::Conflict);
            }
            inspected
        };
        let entry = &inspected.remote.entry;
        if entry.name != request.entry.name || entry.parents != request.entry.parents
            || (entry.mime_type != request.entry.mime_type
                && !(request.expected_revision.is_none() && request.entry.mime_type == "application/octet-stream"
                    && ordinary_file(&entry.mime_type)))
            || (!entry.is_folder() && entry.size != request.entry.size)
        {
            return Err(ProviderError::Conflict);
        }
        if let Some(checksum) = checksum {
            let expected = entry.content_revision.as_deref().ok_or(ProviderError::InvalidResponse)?;
            if !checksum_matches(expected, checksum) {
                return Err(ProviderError::Conflict);
            }
        }
        Ok(inspected.remote)
    }
}

#[async_trait]
impl Drive for Google {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ProviderError::Cancelled),
            result = tokio::time::timeout(AUTH_TIMEOUT, self.authorize_inner(&cancel)) => {
                result.unwrap_or_else(|_| Err(ProviderError::Configuration(
                    "Google sign-in timed out. Choose Connect to try again.".into(),
                )))
            }
        }
    }

    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        let client_id = self.client_id()?;
        if credentials.refresh_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let mut form = vec![
            ("client_id", client_id),
            ("refresh_token", credentials.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ];
        if let Some(secret) = self.client_secret {
            form.push(("client_secret", secret));
        }
        let response = self.client.post(TOKEN_URL).form(&form).policy_send().await?;
        decode_token(response).await?.credentials(Some(&credentials.refresh_token))
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if credentials.access_token.is_empty() { return Err(ProviderError::Unauthorized); }
        if !valid_id(folder) { return Err(ProviderError::InvalidResponse); }
        let response = self.resource_request(self.client.get(format!("{}/files/{folder}", self.drive_url())), credentials, &[folder])
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", "id,mimeType,trashed"), ("supportsAllDrives", "true")])
            .policy_send().await?;
        let scope: ScopeMetadata = metadata_json(response).await?;
        if scope.id != folder || scope.mime_type != "application/vnd.google-apps.folder" {
            return Err(ProviderError::InvalidResponse);
        }
        if scope.trashed { return Err(ProviderError::NotFound); }
        Ok(())
    }


    async fn inspect(&self, credentials: &Credentials, entry_id: &str) -> Result<RemoteFile, ProviderError> {
        Ok(self.remote_metadata(credentials, entry_id).await?.remote)
    }
    async fn inspect_deletion(&self, credentials: &Credentials, entry_id: &str) -> Result<DeletionRemote, ProviderError> {
        let current = self.remote_metadata_with_trash(credentials, entry_id, true).await?;
        if !ordinary_file(&current.remote.entry.mime_type) {
            return Err(ProviderError::Configuration("Deletion conflict resolution supports ordinary files only; folders, shortcuts and native Google documents remain held.".into()));
        }
        Ok(DeletionRemote { file: current.remote, trashed: current.trashed })
    }

    async fn delete_conflict_file(&self, credentials: &Credentials, expected: &DeletionRemote) -> Result<(), ProviderError> {
        if credentials.access_token.is_empty() { return Err(ProviderError::Unauthorized); }
        if !valid_id(&expected.file.entry.id) { return Err(ProviderError::InvalidResponse); }
        if !strong_revision(&expected.file.revision) { return Err(missing_revision()); }
        if !ordinary_file(&expected.file.entry.mime_type) {
            return Err(ProviderError::Configuration("Deletion conflict resolution supports ordinary files only; folders, shortcuts and native Google documents remain held.".into()));
        }
        // Revalidate the exact reviewed state, including Trash and namespace.
        // Missing identity/access is never evidence that deletion succeeded.
        let current = self.remote_metadata_with_trash(credentials, &expected.file.entry.id, true).await?;
        if current.trashed != expected.trashed || current.remote.revision != expected.file.revision
            || current.remote.entry != expected.file.entry
        {
            return Err(ProviderError::Conflict);
        }
        if !current.can_delete {
            return Err(ProviderError::PermissionDenied("Google does not permit permanently deleting this item. Trashing or removing access is not a substitute.".into()));
        }
        let response = check_drive_response(self.resource_request(self.client.delete(format!("{}/files/{}", self.metadata_url(), expected.file.entry.id)), credentials, &[&expected.file.entry.id])
            .bearer_auth(&credentials.access_token)
            .header(reqwest::header::IF_MATCH, &expected.file.revision)
            .query(&[("supportsAllDrives", "true")])
            .policy_send().await?).await?;
        if response.status() != StatusCode::NO_CONTENT { return Err(ProviderError::InvalidResponse); }
        Ok(())
    }


    async fn mutate_namespace(&self, credentials: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        if credentials.access_token.is_empty() { return Err(ProviderError::Unauthorized); }
        if !valid_id(&expected.entry.id) { return Err(ProviderError::InvalidResponse); }
        if !strong_revision(&expected.revision) { return Err(missing_revision()); }
        if let Some(desired) = desired {
            if desired.id != expected.entry.id || desired.mime_type != expected.entry.mime_type
                || desired.shortcut != expected.entry.shortcut
                || desired.name.is_empty() || matches!(desired.name.as_str(), "." | "..")
                || desired.mount_name().len() > 255 || desired.name.contains(['/', '\0'])
                || desired.parents.len() != 1 || !valid_id(&desired.parents[0]) || desired.parents[0] == desired.id
            {
                return Err(ProviderError::InvalidResponse);
            }
        }
        // A 404 is missing access or missing identity, never proof that a prior
        // permanent deletion succeeded. Leave it as an error for reconciliation.
        let current = self.remote_metadata(credentials, &expected.entry.id).await?;
        if current.remote.revision != expected.revision || current.remote.entry != expected.entry {
            return Err(ProviderError::Conflict);
        }
        let url = format!("{}/files/{}", self.metadata_url(), expected.entry.id);
        if let Some(desired) = desired {
            if desired.name != expected.entry.name && !current.can_rename {
                return Err(ProviderError::PermissionDenied("Google does not permit renaming this item. Check sharing and content restrictions.".into()));
            }
            let moving = desired.parents != expected.entry.parents;
            if moving {
                let parent = self.remote_metadata(credentials, &desired.parents[0]).await?;
                if !parent.remote.entry.is_folder() { return Err(ProviderError::Conflict); }
                if !parent.remote.can_add_children {
                    return Err(ProviderError::PermissionDenied("Google does not permit adding items to the destination folder.".into()));
                }
                let can_move = if current.drive_id == parent.drive_id {
                    current.can_move_within_drive
                } else {
                    current.can_move_out_of_drive
                };
                if !can_move {
                    return Err(ProviderError::PermissionDenied("Google does not permit moving this item to the destination drive.".into()));
                }
            }
            let mut request = self.resource_request(self.client.patch(url), credentials, &[&expected.entry.id, &desired.parents[0]])
                .bearer_auth(&credentials.access_token)
                .header(reqwest::header::IF_MATCH, &expected.revision)
                .query(&[("fields", REMOTE_V2_FIELDS), ("supportsAllDrives", "true")]);
            if moving {
                let mut removed = String::new();
                for parent in &expected.entry.parents {
                    if !desired.parents.contains(parent) {
                        if !removed.is_empty() { removed.push(','); }
                        removed.push_str(parent);
                    }
                }
                if !expected.entry.parents.contains(&desired.parents[0]) {
                    request = request.query(&[("addParents", desired.parents[0].as_str())]);
                }
                if !removed.is_empty() { request = request.query(&[("removeParents", removed.as_str())]); }
            }
            let response = request.json(&serde_json::json!({"title": &desired.name})).policy_send().await?;
            let updated = inspected_response(response, &expected.entry.id).await?.remote;
            if updated.entry.name != desired.name || updated.entry.parents != desired.parents
                || updated.entry.mime_type != expected.entry.mime_type || updated.entry.size != expected.entry.size
                || updated.entry.content_revision != expected.entry.content_revision
                || updated.entry.shortcut != expected.entry.shortcut
            {
                return Err(ProviderError::Conflict);
            }
            Ok(Some(updated))
        } else {
            if !current.can_delete {
                return Err(ProviderError::PermissionDenied("Google does not permit permanently deleting this item. Trashing or removing access is not a substitute.".into()));
            }
            if current.remote.entry.is_folder() {
                // A folder ETag does not atomically condition the child set.
                // Even a fresh empty listing cannot prevent concurrent child
                // creation before Drive recursively deletes the folder.
                return Err(ProviderError::Configuration("Folder deletion held: Drive cannot atomically guarantee emptiness; concurrent children must not be recursively deleted.".into()));
            }
            let response = check_drive_response(self.resource_request(self.client.delete(url), credentials, &[&expected.entry.id])
                .bearer_auth(&credentials.access_token)
                .header(reqwest::header::IF_MATCH, &expected.revision)
                .query(&[("supportsAllDrives", "true")])
                .policy_send().await?).await?;
            if response.status() != StatusCode::NO_CONTENT { return Err(ProviderError::InvalidResponse); }
            Ok(None)
        }
    }

    async fn reserve_id(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let response = self.client.get(format!("{}/files/generateIds", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[("count", "1"), ("space", "drive"), ("type", "files")])
            .policy_send().await?;
        let mut generated: GeneratedIds = metadata_json(response).await?;
        if generated.ids.len() != 1 || generated.space != "drive" || !valid_id(&generated.ids[0]) {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(generated.ids.remove(0))
    }

    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let entry = &request.entry;
        if !valid_id(&entry.id) || entry.name.is_empty() || entry.parents.len() != 1
            || entry.parents.iter().any(|parent| !valid_id(parent))
            || (!entry.is_folder() && !ordinary_file(&entry.mime_type))
        {
            return Err(ProviderError::InvalidResponse);
        }
        if let Some(revision) = &request.expected_revision {
            if !strong_revision(revision) {
                return Err(ProviderError::Conflict);
            }
            let current = self.inspect(credentials, &entry.id).await?;
            if current.revision != *revision
                || current.entry.parents != entry.parents || current.entry.name != entry.name
                || current.entry.mime_type != entry.mime_type
            {
                return Err(ProviderError::Conflict);
            }
            if !current.can_edit {
                return Err(ProviderError::PermissionDenied("Google does not permit editing this file. Check sharing and content restrictions.".into()));
            }
            if entry.is_folder() {
                return Err(ProviderError::Configuration("Folder uploads create folders only; moving or renaming existing folders is not supported.".into()));
            }
        } else {
            let parent = self.inspect(credentials, &entry.parents[0]).await?;
            if !parent.entry.is_folder() {
                return Err(ProviderError::Conflict);
            }
            if !parent.can_add_children {
                return Err(ProviderError::PermissionDenied("Google does not permit creating files in this folder. Check its sharing permissions.".into()));
            }
        }
        let metadata = serde_json::json!({"id": &entry.id, "name": &entry.name,
            "mimeType": &entry.mime_type, "parents": &entry.parents});
        if entry.is_folder() {
            let response = self.client.post(format!("{}/files", self.drive_url()))
                .bearer_auth(&credentials.access_token)
                .query(&[("fields", REMOTE_FIELDS), ("supportsAllDrives", "true")])
                .json(&metadata).policy_send().await?;
            return self.completed_upload(credentials, response, request, None).await;
        }
        // The engine supplies an immutable, durable per-generation source. Open
        // without following a local symlink, and never materialize the whole file.
        let mut file = tokio::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW)
            .open(source).await.map_err(|_| upload_source_error())?;
        let source_metadata = file.metadata().await.map_err(|_| upload_source_error())?;
        let size = source_metadata.len();
        if !source_metadata.is_file() || entry.size.as_deref().and_then(|size| size.parse::<u64>().ok()) != Some(size) {
            return Err(upload_source_error());
        }
        if let Some(revision) = &request.expected_revision {
            // A resumable initiation condition is not a documented final-commit
            // condition. Replace existing contents in one conditional request.
            let (reader, mut checksum, progress) = UploadSource::new(file, size);
            let upload = self.resource_request(self.upload_client.put(format!("{}/files/{}", self.update_url(), entry.id)), credentials, &[&entry.id])
                .bearer_auth(&credentials.access_token)
                .query(&[("uploadType", "media"), ("fields", REMOTE_V2_FIELDS), ("supportsAllDrives", "true")])
                .header(reqwest::header::IF_MATCH, revision)
                .header(reqwest::header::CONTENT_TYPE, &entry.mime_type)
                .header(reqwest::header::CONTENT_LENGTH, size)
                .timeout(Duration::from_secs(24 * 60 * 60))
                .body(reqwest::Body::wrap_stream(ReaderStream::new(reader)))
                .policy_send();
            tokio::pin!(upload);
            let response = loop {
                let deadline = *progress.borrow() + self.upload_idle_timeout;
                tokio::select! {
                    result = &mut upload => break result?,
                    _ = tokio::time::sleep_until(deadline) => {
                        if progress.borrow().elapsed() >= self.upload_idle_timeout {
                            return Err(ProviderError::Unavailable);
                        }
                    }
                }
            };
            let response = check_drive_response(response).await?;
            let checksum = checksum.try_recv().map_err(|_| upload_source_error())?;
            return self.completed_upload(credentials, response, request, Some(&checksum)).await;
        }
        let initiation = self.client.post(format!("{}/files", self.upload_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[("uploadType", "resumable"), ("fields", REMOTE_FIELDS), ("supportsAllDrives", "true")])
            .header("X-Upload-Content-Type", &entry.mime_type)
            .header("X-Upload-Content-Length", size)
            .json(&metadata);
        let response = initiation.policy_send().await?;
        let response = check_drive_response(response).await?;
        if response.status() != StatusCode::OK {
            return Err(ProviderError::InvalidResponse);
        }
        let session = upload_session(&response, self.upload_url())?;
        let mut offset = 0u64;
        let mut checksum = Sha256::new();
        loop {
            let length = (size - offset).min(UPLOAD_CHUNK as u64) as usize;
            let mut chunk = vec![0; length];
            file.read_exact(&mut chunk).await.map_err(|_| upload_source_error())?;
            checksum.update(&chunk);
            let end = offset + length as u64;
            let mut upload = self.client.put(session.clone())
                .bearer_auth(&credentials.access_token)
                .header(reqwest::header::CONTENT_TYPE, &entry.mime_type)
                .header(reqwest::header::CONTENT_LENGTH, length)
                .body(chunk);
            if size != 0 {
                upload = upload.header(reqwest::header::CONTENT_RANGE, format!("bytes {offset}-{}/{size}", end - 1));
            }
            let response = upload.policy_send().await?;
            if end == size {
                let checksum = checksum.finalize();
                return self.completed_upload(credentials, response, request, Some(&checksum)).await;
            }
            if response.status().as_u16() != 308 {
                check_drive_response(response).await?;
                return Err(ProviderError::InvalidResponse);
            }
            let received = response.headers().get(reqwest::header::RANGE)
                .and_then(|range| range.to_str().ok())
                .and_then(|range| range.strip_prefix("bytes=0-"))
                .and_then(|last| last.parse::<u64>().ok())
                .and_then(|last| last.checked_add(1));
            if received != Some(end) {
                // Unknown/partial receipt is not success. Keep the durable source;
                // the engine will reconcile this reserved identity before retry.
                return Err(ProviderError::Unavailable);
            }
            offset = end;
        }
    }

    async fn shortcut_target(&self, credentials: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        if !shortcut.is_shortcut() { return Err(ProviderError::InvalidResponse); }
        let details = shortcut.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?;
        if !valid_shortcut(details) { return Err(ProviderError::InvalidResponse); }
        let file = self.current_file_with_key(credentials, &details.target_id, details.target_resource_key.as_deref()).await?;
        if file.trashed { return Err(ProviderError::NotFound); }
        // Cache only after this account has positively accessed the target.
        if let Some(key) = &details.target_resource_key {
            self.resource_keys.lock().expect("resource-key cache poisoned")
                .entry(Self::credential_scope(credentials)).or_default()
                .insert(details.target_id.clone(), key.clone());
        }
        Ok(file.into_entry())
    }

    async fn native_document(&self, credentials: &Credentials, id: &str) -> Result<Entry, ProviderError> {
        let file = self.current_file(credentials, id).await?;
        if file.trashed { return Err(ProviderError::NotFound); }
        let entry = file.into_entry();
        if entry.native_kind().is_none() { return Err(ProviderError::Configuration("Entry is no longer a supported Google document; refresh metadata".into())); }
        Ok(entry)
    }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        self.list_in_drive(credentials, folder, page, None).await
    }

    async fn shared_drives(&self, credentials: &Credentials, page: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        if page.is_some_and(|token| !valid_page_token(token)) {
            return Err(ProviderError::InvalidResponse);
        }
        if credentials.access_token.is_empty() { return Err(ProviderError::Unauthorized); }
        let mut request = self.client.get(format!("{}/drives", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", "drives(id,name),nextPageToken"), ("pageSize", "100")]);
        if let Some(page) = page { request = request.query(&[("pageToken", page)]); }
        let listing: SharedDriveList = metadata_json(request.policy_send().await?).await?;
        let mut ids = std::collections::HashSet::with_capacity(listing.drives.len());
        if listing.drives.len() > 100 || listing.drives.iter().any(|drive| !valid_id(&drive.id) || !ids.insert(&drive.id))
            || listing.next_page_token.as_deref().is_some_and(|token| !valid_page_token(token) || Some(token) == page)
        {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(SharedDrivesPage {
            drives: listing.drives.into_iter().map(|drive| SharedDrive {
                id: drive.id, name: drive.name, available: true, last_success: None, error: None,
            }).collect(),
            next_page: listing.next_page_token,
        })
    }

    async fn list_in_drive(&self, credentials: &Credentials, folder: &str, page: Option<&str>, drive_id: Option<&str>) -> Result<Page, ProviderError> {
        // Strict IDs exclude quote/backslash characters, so none can escape the
        // Drive query literal or introduce another query predicate.
        if !valid_id(folder) || page.is_some_and(|token| !valid_page_token(token))
            || drive_id.is_some_and(|id| !valid_id(id)) {
            return Err(ProviderError::InvalidResponse);
        }
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let query = format!("'{folder}' in parents and trashed = false");
        let mut request = self.resource_request(self.client.get(format!("{}/files", self.drive_url())), credentials, &[folder])
            .bearer_auth(&credentials.access_token)
            .query(&[
                ("q", query.as_str()),
                ("fields", &format!("files({FILE_FIELDS}),nextPageToken,incompleteSearch")),
                ("pageSize", "1000"),
                ("spaces", "drive"),
                ("corpora", if drive_id.is_some() { "drive" } else { "user" }),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
            ]);
        if let Some(drive_id) = drive_id {
            request = request.query(&[("driveId", drive_id)]);
        }
        if let Some(page) = page {
            request = request.query(&[("pageToken", page)]);
        }
        let response = request.policy_send().await?;
        let listing: FileList = metadata_json(response).await?;
        if listing.files.len() > 1000 || listing.files.iter().any(|file| {
            !file.valid() || file.trashed
                || !file.parents.iter().any(|id| id == folder)
        }) || listing.next_page_token.as_deref().is_some_and(|token| !valid_page_token(token) || Some(token) == page) {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(Page {
            entries: listing.files.into_iter().map(DriveFile::into_entry).collect(),
            next_page: listing.next_page_token,
            incomplete: listing.incomplete_search,
        })
    }

    async fn list_shared(&self, credentials: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> {
        if page.is_some_and(|token| !valid_page_token(token)) {
            return Err(ProviderError::InvalidResponse);
        }
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let mut request = self.client.get(format!("{}/files", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[
                ("q", "sharedWithMe = true and mimeType = 'application/vnd.google-apps.folder' and trashed = false"),
                ("fields", &format!("files({FILE_FIELDS}),nextPageToken,incompleteSearch")),
                ("pageSize", "1000"), ("spaces", "drive"), ("corpora", "user"),
                ("supportsAllDrives", "true"), ("includeItemsFromAllDrives", "true"),
            ]);
        if let Some(page) = page {
            request = request.query(&[("pageToken", page)]);
        }
        let response = request.policy_send().await?;
        let listing: FileList = metadata_json(response).await?;
        if listing.files.len() > 1000 || listing.files.iter().any(|file| {
            !file.valid() || file.trashed || file.mime_type != "application/vnd.google-apps.folder"
        }) || listing.next_page_token.as_ref().is_some_and(|token| !valid_page_token(token)) {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(Page {
            entries: listing.files.into_iter().map(|mut file| {
                file.shared_with_me = Some(true);
                file.into_entry()
            }).collect(),
            next_page: listing.next_page_token,
            incomplete: listing.incomplete_search,
        })
    }

    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.start_drive_changes(credentials, None).await
    }

    async fn start_drive_changes(&self, credentials: &Credentials, drive_id: Option<&str>) -> Result<String, ProviderError> {
        if drive_id.is_some_and(|id| !valid_id(id)) { return Err(ProviderError::InvalidResponse); }
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        // User-scoped tokens have no restrictToMyDrive parameter; shared-drive
        // tokens must be obtained and consumed with the same drive ID.
        let mut request = self.client.get(format!("{}/changes/startPageToken", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[("fields", "startPageToken")]);
        if let Some(drive_id) = drive_id {
            request = request.query(&[("driveId", drive_id), ("supportsAllDrives", "true")]);
        }
        let start: StartPageToken = metadata_json(request.policy_send().await?).await?;
        if !valid_page_token(&start.start_page_token) {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(start.start_page_token)
    }

    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        self.drive_changes(credentials, cursor, None).await
    }

    async fn drive_changes(&self, credentials: &Credentials, cursor: &str, drive_id: Option<&str>) -> Result<ChangesPage, ProviderError> {
        if !valid_page_token(cursor) || drive_id.is_some_and(|id| !valid_id(id)) {
            return Err(ProviderError::InvalidResponse);
        }
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        let mut request = self.client.get(format!("{}/changes", self.drive_url()))
            .bearer_auth(&credentials.access_token)
            .query(&[
                ("pageToken", cursor),
                ("pageSize", "1000"),
                ("spaces", "drive"),
                ("restrictToMyDrive", "false"),
                ("includeRemoved", "true"),
                ("includeItemsFromAllDrives", "true"),
                ("supportsAllDrives", "true"),
                ("fields", &format!("changes(changeType,driveId,fileId,removed,file({FILE_FIELDS})),nextPageToken,newStartPageToken")),
            ]);
        if let Some(drive_id) = drive_id { request = request.query(&[("driveId", drive_id)]); }
        let response = request.policy_send().await?;
        if matches!(response.status(), StatusCode::BAD_REQUEST | StatusCode::GONE) {
            return Err(ProviderError::Configuration(
                "Google rejected the metadata change cursor. Retry discovery to start a fresh metadata enumeration.".into(),
            ));
        }
        let listing: ChangeList = metadata_json(response).await?;
        if listing.changes.len() > 1000
            || listing.next_page_token.is_some() == listing.new_start_page_token.is_some()
            || listing.next_page_token.as_ref().is_some_and(|token| !valid_page_token(token) || token == cursor)
            || listing.new_start_page_token.as_ref().is_some_and(|token| !valid_page_token(token))
        {
            return Err(ProviderError::InvalidResponse);
        }
        let mut changes = Vec::with_capacity(listing.changes.len());
        for change in listing.changes {
            match change.change_type.as_deref() {
                Some("drive") => {
                    let id = change.drive_id.ok_or(ProviderError::InvalidResponse)?;
                    if !valid_id(&id) || drive_id.is_some_and(|drive_id| id != drive_id)
                        || change.file_id.is_some() || change.file.is_some()
                    {
                        return Err(ProviderError::InvalidResponse);
                    }
                    // Membership loss is not positive file-deletion evidence.
                    // Surface the root's ambiguous removal so the engine pauses
                    // this scope; ordinary drive updates need no file application.
                    if change.removed {
                        changes.push(MetadataChange { id, entry: None, removed: true });
                    }
                    continue;
                }
                None | Some("file") => {}
                Some(_) => return Err(ProviderError::InvalidResponse),
            }
            let file_id = change.file_id.ok_or(ProviderError::InvalidResponse)?;
            if !valid_id(&file_id) {
                return Err(ProviderError::InvalidResponse);
            }
            if let Some(file) = &change.file {
                if !file.valid() || file.id != file_id
                {
                    return Err(ProviderError::InvalidResponse);
                }
            } else if !change.removed {
                return Err(ProviderError::InvalidResponse);
            }
            // The change log exposes current state, not a historical delete replay.
            // A removed event can also mean lost access. Only readable, current
            // trashed metadata is positive deletion evidence; 404 is ambiguous.
            let file = if change.removed || change.file.as_ref().is_some_and(|file| file.trashed) {
                match self.current_file(credentials, &file_id).await {
                    Ok(file) => Some(file),
                    Err(ProviderError::NotFound | ProviderError::PermissionDenied(_)) => None,
                    Err(error) => return Err(error),
                }
            } else {
                change.file
            };
            let removed = file.as_ref().is_none_or(|file| file.trashed);
            changes.push(MetadataChange {
                id: file_id,
                entry: file.map(DriveFile::into_entry),
                removed,
            });
        }
        Ok(ChangesPage {
            changes,
            next_page: listing.next_page_token,
            new_start: listing.new_start_page_token,
        })
    }

    async fn name_metadata(&self, credentials: &Credentials, id: &str) -> Result<NameMetadata, ProviderError> {
        if !valid_id(id) { return Err(ProviderError::InvalidResponse); }
        let response = check_drive_response(self.resource_request(self.client.get(format!("{}/files/{id}", self.drive_v2_url)), credentials, &[id])
            .bearer_auth(&credentials.access_token).query(&[("fields", NAME_FIELDS_V2), ("supportsAllDrives", "true")])
            .policy_send().await?).await?;
        parse_name_metadata(response, id).await
    }
    async fn rename(&self, credentials: &Credentials, expected: &NameMetadata, name: &str) -> Result<Entry, ProviderError> {
        let revision = expected.revision.as_deref().filter(|value| strong_etag(value)).ok_or_else(|| ProviderError::Configuration("Google omitted a strong conditional rename ETag; inspection remains available, no rename attempted".into()))?;
        let current = self.name_metadata(credentials, &expected.entry.id).await?;
        if !expected.can_rename || !current.can_rename { return Err(ProviderError::PermissionDenied("Remote rename permission was removed; refresh before retrying".into())); }
        if current.entry != expected.entry || current.revision != expected.revision { return Err(ProviderError::Conflict); }
        let response = self.resource_request(self.client.patch(format!("{}/files/{}", self.drive_v2_url, expected.entry.id)), credentials, &[&expected.entry.id])
            .bearer_auth(&credentials.access_token).header(reqwest::header::IF_MATCH, revision)
            .query(&[("fields", NAME_FIELDS_V2), ("supportsAllDrives", "true")])
            .json(&serde_json::json!({"title":name})).policy_send().await?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Err(ProviderError::Conflict);
        }
        let metadata = parse_name_metadata(response, &expected.entry.id).await?;
        if metadata.entry.name != name || metadata.entry.parents != expected.entry.parents || metadata.entry.mime_type != expected.entry.mime_type
            || metadata.entry.shortcut != expected.entry.shortcut {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(metadata.entry)
    }

    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        if credentials.access_token.is_empty() {
            return Err(ProviderError::Unauthorized);
        }
        if !valid_id(&entry.id) {
            return Err(ProviderError::InvalidResponse);
        }
        if !ordinary_file(&entry.mime_type) {
            return Err(unsupported_content());
        }
        if entry.version.as_deref().is_none_or(|version| !decimal(version)) {
            return Err(ProviderError::Configuration("This file has no verified Drive version. Refresh discovery before opening it.".into()));
        }
        let before = self.content_metadata(credentials, entry).await?;
        let response = self.resource_request(self.client.get(format!("{}/files/{}", self.drive_url(), entry.id)), credentials, &[&entry.id])
            .bearer_auth(&credentials.access_token)
            .query(&[("alt", "media"), ("supportsAllDrives", "true")])
            // The metadata client's short total timeout must not limit large files.
            // The client still enforces a 30-second stall timeout between reads.
            .timeout(Duration::from_secs(24 * 60 * 60))
            .policy_send().await?;
        stream_content(response, &before, destination).await?;
        let after = self.content_metadata(credentials, entry).await?;
        if before != after {
            return Err(changed_content());
        }
        Ok(())
    }
}

fn browser_error() -> ProviderError {
    ProviderError::Configuration("Cannot launch the system browser with xdg-open. Install/configure a default desktop browser and retry Connect.".into())
}

fn random_token() -> Result<Zeroizing<String>, ProviderError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.try_fill_bytes(bytes.as_mut()).map_err(|_| ProviderError::Unavailable)?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref())))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_page_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 8192 && !token.chars().any(char::is_control)
}

async fn receive_callback(listener: &TcpListener, host: &str, state: &str) -> Result<Zeroizing<String>, ProviderError> {
    loop {
        let (mut socket, peer) = listener.accept().await.map_err(|_| ProviderError::Unavailable)?;
        if !peer.ip().is_loopback() {
            continue;
        }
        // Ignore malformed/unrelated local traffic, including browser favicon
        // requests. Only a callback bearing this flow's state may terminate it.
        if let Ok(Ok(Some(result))) = tokio::time::timeout(
            CALLBACK_TIMEOUT, read_callback(&mut socket, host, state),
        ).await {
            return result;
        }
    }
}

async fn read_callback(socket: &mut TcpStream, host: &str, state: &str)
    -> std::io::Result<Option<Result<Zeroizing<String>, ProviderError>>>
{
    let mut request = Zeroizing::new(Vec::with_capacity(2048));
    let mut chunk = [0u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let count = socket.read(&mut chunk).await?;
        if count == 0 { return Ok(None); }
        if request.len() + count > MAX_CALLBACK {
            chunk.zeroize();
            send_callback_reply(socket, false).await?;
            return Ok(None);
        }
        request.extend_from_slice(&chunk[..count]);
        chunk.zeroize();
    }
    let Ok(text) = std::str::from_utf8(&request) else {
        send_callback_reply(socket, false).await?;
        return Ok(None);
    };
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next();
    let target = first.next().unwrap_or_default();
    let version = first.next();
    let mut hosts = lines.take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map(|(_, value)| value.trim());
    if method != Some("GET") || !matches!(version, Some("HTTP/1.1" | "HTTP/1.0"))
        || first.next().is_some() || hosts.next() != Some(host) || hosts.next().is_some()
    {
        send_callback_reply(socket, false).await?;
        return Ok(None);
    }
    let Some(("/oauth2/callback", query)) = target.split_once('?') else {
        send_callback_reply(socket, false).await?;
        return Ok(None);
    };
    let mut received_state = None;
    let mut code = None;
    let mut error = None;
    let mut duplicate = false;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match name.as_ref() {
            "state" => &mut received_state,
            "code" => &mut code,
            "error" => &mut error,
            _ => continue,
        };
        if slot.is_some() { duplicate = true; }
        *slot = Some(Zeroizing::new(value.into_owned()));
    }
    if duplicate || received_state.as_deref().map(String::as_str) != Some(state)
        || code.is_some() == error.is_some()
    {
        send_callback_reply(socket, false).await?;
        return Ok(None);
    }
    let result = if let Some(error) = error {
        if error.as_str() == "access_denied" {
            Err(ProviderError::Cancelled)
        } else {
            Err(ProviderError::Configuration("Google could not authorize this sign-in. Retry Connect; if it persists, contact the publisher to check OAuth consent and Desktop client provisioning.".into()))
        }
    } else if let Some(code) = code.filter(|code| !code.is_empty()) {
        Ok(code)
    } else {
        send_callback_reply(socket, false).await?;
        return Ok(None);
    };
    // A disconnected browser must not discard a valid authorization response.
    let _ = send_callback_reply(socket, result.is_ok()).await;
    Ok(Some(result))
}

async fn send_callback_reply(socket: &mut TcpStream, accepted: bool) -> std::io::Result<()> {
    let (status, body) = if accepted {
        ("200 OK", "Google sign-in response received. Return to Syncjetty to check connection status. You can close this tab.")
    } else {
        ("400 Bad Request", "This sign-in response was not accepted. Return to Syncjetty; retry Connect if necessary.")
    };
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}", body.len());
    socket.write_all(response.as_bytes()).await?;
    socket.shutdown().await
}

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct TokenResponse {
    access_token: String,
    token_type: String,
    refresh_token: Option<String>,
    scope: Option<String>,
}

impl TokenResponse {
    fn credentials(mut self, previous: Option<&str>) -> Result<Credentials, ProviderError> {
        if !self.token_type.eq_ignore_ascii_case("Bearer") || self.access_token.is_empty()
            || self.access_token.len() > MAX_SECRET
        {
            return Err(ProviderError::InvalidResponse);
        }
        if self.scope.as_ref().is_some_and(|scopes| !scopes.split_whitespace().any(|scope| scope == DRIVE_SCOPE))
        {
            return Err(ProviderError::Unauthorized);
        }
        let refresh_token = self.refresh_token.take()
            .filter(|token| !token.is_empty())
            .or_else(|| previous.map(str::to_owned))
            .ok_or(ProviderError::Unauthorized)?;
        if refresh_token.len() > MAX_SECRET {
            let mut refresh_token = refresh_token;
            refresh_token.zeroize();
            return Err(ProviderError::InvalidResponse);
        }
        Ok(Credentials { access_token: std::mem::take(&mut self.access_token), refresh_token })
    }
}

#[derive(Deserialize)]
struct OAuthError { error: String }

async fn decode_token(response: Response) -> Result<TokenResponse, ProviderError> {
    let status = response.status();
    let body = bounded_body(response, MAX_TOKEN_RESPONSE).await?;
    if status.is_success() {
        return serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidResponse);
    }
    let code = serde_json::from_slice::<OAuthError>(&body).ok().map(|error| error.error);
    match code.as_deref() {
        Some("invalid_grant") => Err(ProviderError::Unauthorized),
        Some("invalid_client" | "unauthorized_client" | "deleted_client") => Err(ProviderError::Configuration(
            "Google rejected this build's OAuth client. Contact the Syncjetty publisher for a correctly provisioned release.".into(),
        )),
        _ if status == StatusCode::UNAUTHORIZED => Err(ProviderError::Unauthorized),
        _ if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => Err(ProviderError::Unavailable),
        _ => Err(ProviderError::InvalidResponse),
    }
}

async fn bounded_body(mut response: Response, max: usize) -> Result<Zeroizing<Vec<u8>>, ProviderError> {
    if response.content_length().is_some_and(|size| size > max as u64) {
        return Err(ProviderError::InvalidResponse);
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = tokio::time::timeout(UPLOAD_IDLE_TIMEOUT, response.chunk()).await
        .map_err(|_| ProviderError::Unavailable)?.map_err(|_| ProviderError::Unavailable)? {
        count_http(|counters| counters.response_consumed_payload_bytes += chunk.len() as u64);
        if chunk.len() > max - body.len() { return Err(ProviderError::InvalidResponse); }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn metadata_json<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, ProviderError> {
    let response = check_drive_response(response).await?;
    let body = bounded_body(response, MAX_METADATA_RESPONSE).await?;
    serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidResponse)
}

#[derive(Deserialize)]
struct DriveErrorResponse { error: DriveError }
#[derive(Deserialize)]
struct DriveError {
    #[serde(default)]
    errors: Vec<DriveErrorReason>,
}
#[derive(Deserialize)]
struct DriveErrorReason { reason: String }

async fn check_drive_response(response: Response) -> Result<Response, ProviderError> {
    match response.status() {
        StatusCode::UNAUTHORIZED => Err(ProviderError::Unauthorized),
        StatusCode::FORBIDDEN => {
            let insufficient_scope = response.headers().get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("insufficient_scope"));
            let body = bounded_body(response, MAX_METADATA_RESPONSE).await?;
            let error = serde_json::from_slice::<DriveErrorResponse>(&body).ok();
            let reasons = error.as_ref().map(|error| error.error.errors.as_slice()).unwrap_or_default();
            if insufficient_scope || reasons.iter().any(|error| error.reason == "insufficientPermissions") {
                Err(ProviderError::Unauthorized)
            } else if reasons.iter().any(|error| matches!(error.reason.as_str(), "rateLimitExceeded" | "userRateLimitExceeded" | "dailyLimitExceeded")) {
                count_http(|counters| counters.throttled_responses += 1);
                Err(ProviderError::Unavailable)
            } else {
                Err(ProviderError::PermissionDenied("Google denied this operation. Check file/folder sharing, content restrictions and account storage limits.".into()))
            }
        }
        StatusCode::NOT_FOUND => Err(ProviderError::NotFound),
        StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED => Err(ProviderError::Conflict),
        StatusCode::TOO_MANY_REQUESTS => Err(ProviderError::Unavailable),
        status if status.is_server_error() => Err(ProviderError::Unavailable),
        status if status.is_success() => Ok(response),
        _ => Err(ProviderError::InvalidResponse),
    }
}

#[derive(Deserialize)]
struct GeneratedIds { ids: Vec<String>, space: String }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2Metadata {
    id: String,
    title: String,
    mime_type: String,
    #[serde(default)]
    parents: Vec<V2Parent>,
    modified_date: Option<String>,
    file_size: Option<String>,
    version: Option<String>,
    labels: V2Labels,
    etag: Option<String>,
    sha256_checksum: Option<String>,
    md5_checksum: Option<String>,
    shortcut_details: Option<ShortcutDetails>,
    drive_id: Option<String>,
    #[serde(default)]
    capabilities: WriteCapabilities,
}

#[derive(Deserialize)]
struct V2Parent { id: String }

#[derive(Deserialize)]
struct V2Labels { trashed: bool }

impl V2Metadata {
    fn into_inspected(self, expected_id: &str) -> Result<InspectedFile, ProviderError> {
        self.into_inspected_with_trash(expected_id, false)
    }

    fn into_inspected_with_trash(self, expected_id: &str, allow_trashed: bool) -> Result<InspectedFile, ProviderError> {
        if self.drive_id.as_deref().is_some_and(|id| !valid_id(id)) { return Err(ProviderError::InvalidResponse); }
        let revision = self.etag.filter(|etag| strong_revision(etag)).ok_or_else(missing_revision)?;
        InspectedMetadata {
            file: DriveFile { id: self.id, name: self.title, mime_type: self.mime_type,
                parents: self.parents.into_iter().map(|parent| parent.id).collect(),
                modified_time: self.modified_date, size: self.file_size, version: self.version,
                trashed: self.labels.trashed, sha256_checksum: self.sha256_checksum, md5_checksum: self.md5_checksum,
                shortcut_details: self.shortcut_details,
                shared_with_me: None, shared_with_me_time: None, owners: vec![], capabilities: Some(self.capabilities) },
        }.into_inspected_with_trash(expected_id, revision, allow_trashed).map(|mut inspected| {
            inspected.remote.entry.access = None;
            inspected.drive_id = self.drive_id;
            inspected
        })
    }
}

#[derive(Deserialize)]
struct InspectedMetadata {
    #[serde(flatten)]
    file: DriveFile,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WriteCapabilities {
    #[serde(default)]
    can_edit: bool,
    #[serde(default)]
    can_add_children: bool,
    can_modify_content: Option<bool>,
    #[serde(default)]
    can_rename: bool,
    #[serde(default)]
    can_delete: bool,
    #[serde(default)]
    can_move_item_within_drive: bool,
    #[serde(default)]
    can_move_item_out_of_drive: bool,
}

struct InspectedFile {
    remote: RemoteFile,
    trashed: bool,
    drive_id: Option<String>,
    can_rename: bool,
    can_delete: bool,
    can_move_within_drive: bool,
    can_move_out_of_drive: bool,
}

impl InspectedMetadata {
    fn into_inspected_with_trash(self, expected_id: &str, revision: String, allow_trashed: bool) -> Result<InspectedFile, ProviderError> {
        if self.file.id != expected_id || !valid_id(&self.file.id) || self.file.mime_type.is_empty()
            || self.file.shortcut_details.as_ref().is_some_and(|details| !valid_shortcut(details))
            || self.file.parents.iter().any(|parent| !valid_id(parent))
            || self.file.version.as_deref().is_none_or(|version| !decimal(version))
            || self.file.size.as_deref().is_some_and(|size| !decimal(size))
            || self.file.sha256_checksum.as_deref().is_some_and(|checksum| checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(ProviderError::InvalidResponse);
        }
        if self.file.trashed && !allow_trashed {
            return Err(ProviderError::NotFound);
        }
        let can_edit = self.file.capabilities.as_ref().is_some_and(|caps| {
            caps.can_edit && (matches!(self.file.mime_type.as_str(), "application/vnd.google-apps.folder" | "application/vnd.google-apps.shortcut") || caps.can_modify_content == Some(true))
        });
        let can_add_children = self.file.capabilities.as_ref().is_some_and(|caps| caps.can_add_children);
        let capabilities = self.file.capabilities.as_ref();
        let can_rename = capabilities.is_some_and(|caps| caps.can_rename);
        let can_delete = capabilities.is_some_and(|caps| caps.can_delete);
        let can_move_within_drive = capabilities.is_some_and(|caps| caps.can_move_item_within_drive);
        let can_move_out_of_drive = capabilities.is_some_and(|caps| caps.can_move_item_out_of_drive);
        let trashed = self.file.trashed;
        let entry = self.file.into_entry();
        Ok(InspectedFile {
            remote: RemoteFile { entry, revision, can_edit, can_add_children },
            trashed,
            drive_id: None, can_rename, can_delete, can_move_within_drive, can_move_out_of_drive,
        })
    }
}

async fn inspected_response(response: Response, expected_id: &str) -> Result<InspectedFile, ProviderError> {
    inspected_response_with_trash(response, expected_id, false).await
}

async fn inspected_response_with_trash(response: Response, expected_id: &str, allow_trashed: bool) -> Result<InspectedFile, ProviderError> {
    let response = check_drive_response(response).await?;
    if response.status() != StatusCode::OK {
        return Err(ProviderError::InvalidResponse);
    }
    let body = bounded_body(response, MAX_METADATA_RESPONSE).await?;
    let metadata: V2Metadata = serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidResponse)?;
    metadata.into_inspected_with_trash(expected_id, allow_trashed)
}

fn strong_revision(revision: &str) -> bool {
    revision.len() >= 2 && revision.len() <= 1024 && revision.starts_with('"') && revision.ends_with('"')
        && revision.as_bytes()[1..revision.len() - 1].iter().all(|byte| matches!(*byte, 0x21 | 0x23..=0x7e | 0x80..=0xff))
}


fn missing_revision() -> ProviderError {
    ProviderError::Configuration("Google did not return a strong file ETag. Mutation is held rather than risk an unconditional overwrite or deletion.".into())
}

fn upload_session(response: &Response, upload_base: &str) -> Result<Url, ProviderError> {
    let session = response.headers().get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok()).and_then(|value| Url::parse(value).ok())
        .ok_or(ProviderError::InvalidResponse)?;
    let base = Url::parse(upload_base).map_err(|_| ProviderError::InvalidResponse)?;
    if session.origin() != base.origin() || !session.username().is_empty()
        || session.password().is_some() || session.fragment().is_some()
        || !(session.path() == format!("{}/files", base.path().trim_end_matches('/'))
            || session.path().starts_with(&format!("{}/files/", base.path().trim_end_matches('/'))))
        || !session.query_pairs().any(|(key, value)| key == "upload_id" && !value.is_empty())
    {
        return Err(ProviderError::InvalidResponse);
    }
    Ok(session)
}

fn checksum_matches(expected: &str, checksum: &[u8]) -> bool {
    expected.len() == checksum.len() * 2 && checksum.iter().enumerate().all(|(index, byte)| {
        u8::from_str_radix(&expected[index * 2..index * 2 + 2], 16).ok() == Some(*byte)
    })
}

struct UploadSource {
    file: tokio::io::Take<tokio::fs::File>,
    remaining: u64,
    checksum: Sha256,
    completed: Option<tokio::sync::oneshot::Sender<[u8; 32]>>,
    progress: tokio::sync::watch::Sender<tokio::time::Instant>,
}

impl UploadSource {
    fn new(file: tokio::fs::File, size: u64) -> (Self, tokio::sync::oneshot::Receiver<[u8; 32]>, tokio::sync::watch::Receiver<tokio::time::Instant>) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let (progress, observed) = tokio::sync::watch::channel(tokio::time::Instant::now());
        let mut source = Self { file: file.take(size), remaining: size, checksum: Sha256::new(), completed: Some(sender), progress };
        if size == 0 { source.finish(); }
        (source, receiver, observed)
    }

    fn finish(&mut self) {
        if let Some(sender) = self.completed.take() {
            let checksum = std::mem::take(&mut self.checksum).finalize();
            let _ = sender.send(checksum.into());
        }
    }
}

impl AsyncRead for UploadSource {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        match Pin::new(&mut self.file).poll_read(cx, buffer) {
            Poll::Ready(Ok(())) => {
                let bytes = &buffer.filled()[before..];
                if bytes.is_empty() && self.remaining != 0 && buffer.remaining() != 0 {
                    return Poll::Ready(Err(std::io::ErrorKind::UnexpectedEof.into()));
                }
                if !bytes.is_empty() { self.progress.send_replace(tokio::time::Instant::now()); }
                self.checksum.update(bytes);
                self.remaining -= bytes.len() as u64;
                if self.remaining == 0 { self.finish(); }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

fn upload_source_error() -> ProviderError {
    ProviderError::Configuration("Cannot read the immutable pending upload file, or its size changed. Local contents remain pending; check disk and working-file permissions.".into())
}

fn ordinary_file(mime: &str) -> bool {
    !mime.is_empty() && !mime.starts_with("application/vnd.google-apps.")
}

fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn unsupported_content() -> ProviderError {
    ProviderError::Configuration("Only ordinary Drive files can be downloaded. Folders, shortcuts and native Google documents are not supported for streamed reads.".into())
}

fn changed_content() -> ProviderError {
    ProviderError::Configuration("This file changed on Google Drive. Refresh discovery before opening it; changed contents were not cached.".into())
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ContentMetadata {
    id: String,
    mime_type: String,
    version: Option<String>,
    size: Option<String>,
    sha256_checksum: Option<String>,
    trashed: bool,
    capabilities: DownloadCapabilities,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct DownloadCapabilities { can_download: bool }

impl ContentMetadata {
    fn verify(&self, entry: &Entry) -> Result<(), ProviderError> {
        if self.id != entry.id || self.trashed {
            return Err(ProviderError::Configuration("This Drive file was removed or is no longer readable.".into()));
        }
        if !self.capabilities.can_download {
            return Err(ProviderError::Configuration("Google does not permit downloading this file. Ask its owner to allow downloads.".into()));
        }
        if !ordinary_file(&self.mime_type) {
            return Err(unsupported_content());
        }
        if self.version.as_deref().is_none_or(|version| !decimal(version)) {
            return Err(ProviderError::InvalidResponse);
        }
        if self.version != entry.version || self.mime_type != entry.mime_type
            || entry.size.as_ref().is_some_and(|size| Some(size) != self.size.as_ref())
        {
            return Err(changed_content());
        }
        self.bytes()?;
        if self.sha256_checksum.as_ref().is_some_and(|checksum| checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit())) {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(())
    }

    fn bytes(&self) -> Result<u64, ProviderError> {
        self.size.as_deref().filter(|size| decimal(size))
            .and_then(|size| size.parse().ok()).ok_or(ProviderError::InvalidResponse)
    }
}

async fn stream_content(response: Response, metadata: &ContentMetadata, destination: &Path) -> Result<(), ProviderError> {
    let mut response = check_drive_response(response).await?;
    let expected = metadata.bytes()?;
    if response.status() != StatusCode::OK
        || response.content_length().is_some_and(|length| length != expected)
    {
        return Err(ProviderError::InvalidResponse);
    }
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(destination).await.map_err(|_| local_content_error())?;
    let mut bytes = 0u64;
    let mut checksum = metadata.sha256_checksum.as_ref().map(|_| Sha256::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| ProviderError::Unavailable)? {
        count_http(|counters| counters.response_consumed_payload_bytes += chunk.len() as u64);
        bytes = bytes.checked_add(chunk.len() as u64).filter(|bytes| *bytes <= expected)
            .ok_or(ProviderError::InvalidResponse)?;
        if let Some(checksum) = &mut checksum {
            checksum.update(&chunk);
        }
        file.write_all(&chunk).await.map_err(|_| local_content_error())?;
    }
    if bytes != expected {
        return Err(ProviderError::InvalidResponse);
    }
    if let (Some(expected), Some(checksum)) = (&metadata.sha256_checksum, checksum) {
        let matches = checksum.finalize().iter().enumerate().all(|(index, byte)| {
            u8::from_str_radix(&expected[index * 2..index * 2 + 2], 16).ok() == Some(*byte)
        });
        if !matches {
            return Err(ProviderError::Configuration("Google file checksum verification failed; incomplete or corrupt contents were not cached.".into()));
        }
    }
    file.sync_all().await.map_err(|_| local_content_error())?;
    Ok(())
}

fn local_content_error() -> ProviderError {
    ProviderError::Configuration("Cannot write the private download file. Check available disk space and cache permissions.".into())
}

#[derive(Deserialize)]
struct About { user: User }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User { permission_id: String, email_address: String, display_name: String }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Root { id: String, mime_type: String }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScopeMetadata { id: String, mime_type: String, trashed: bool }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedDriveList {
    #[serde(default)]
    drives: Vec<DriveMembership>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct DriveMembership { id: String, name: String }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    #[serde(default)]
    files: Vec<DriveFile>,
    next_page_token: Option<String>,
    incomplete_search: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartPageToken { start_page_token: String }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeList {
    #[serde(default)]
    changes: Vec<DriveChange>,
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveChange {
    change_type: Option<String>,
    drive_id: Option<String>,
    file_id: Option<String>,
    #[serde(default)]
    removed: bool,
    file: Option<DriveFile>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    mime_type: String,
    #[serde(default)]
    parents: Vec<String>,
    modified_time: Option<String>,
    size: Option<String>,
    version: Option<String>,
    sha256_checksum: Option<String>,
    md5_checksum: Option<String>,
    shortcut_details: Option<ShortcutDetails>,
    trashed: bool,
    shared_with_me: Option<bool>,
    shared_with_me_time: Option<String>,
    #[serde(default)]
    owners: Vec<DriveOwner>,
    capabilities: Option<WriteCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveOwner {
    display_name: Option<String>,
    email_address: Option<String>,
}

impl DriveFile {
    fn valid(&self) -> bool {
        valid_id(&self.id) && !self.mime_type.is_empty()
            && self.shortcut_details.as_ref().is_none_or(valid_shortcut)
            && self.parents.iter().all(|id| valid_id(id))
    }

    fn into_entry(self) -> Entry {
        Entry { shortcut: self.shortcut_details, access: (self.shared_with_me.is_some() || self.shared_with_me_time.is_some() || self.capabilities.is_some() || !self.owners.is_empty()).then(|| EntryAccess {
            shared_with_me: self.shared_with_me.unwrap_or(self.shared_with_me_time.is_some()),
            owners: self.owners.into_iter().filter_map(|owner| match (owner.display_name, owner.email_address) {
                (Some(name), Some(email)) if !name.is_empty() && !email.is_empty() => Some(format!("{name} <{email}>")),
                (Some(name), _) if !name.is_empty() => Some(name),
                (_, Some(email)) if !email.is_empty() => Some(email),
                _ => None,
            }).collect(),
            can_edit: self.capabilities.as_ref().is_some_and(|caps| caps.can_edit && (self.mime_type == "application/vnd.google-apps.shortcut" || caps.can_modify_content == Some(true))),
            can_add_children: self.capabilities.as_ref().is_some_and(|caps| caps.can_add_children),
        }),
        content_revision: content_revision(&self.mime_type, self.sha256_checksum, self.md5_checksum),
        id: self.id,
        name: self.name,
        mime_type: self.mime_type,
        parents: self.parents,
        modified_time: self.modified_time,
        size: self.size,
        version: self.version, }
    }
}

fn valid_shortcut(details: &ShortcutDetails) -> bool {
    valid_id(&details.target_id) && !details.target_mime_type.is_empty()
        && details.target_resource_key.as_deref().is_none_or(valid_id)
}

fn content_revision(mime: &str, sha256: Option<String>, md5: Option<String>) -> Option<String> {
    if ordinary_file(mime) { sha256.or(md5) } else { None }
}

/// Stores only the long-lived refresh token in the desktop's Secret Service.
/// Access tokens remain in memory and are renewed after loading credentials.
#[derive(Default)]
pub struct SecretService;

impl CredentialStore for SecretService {
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        validate_account(account)?;
        let mut output = secret_tool(&["lookup", "application", "syncjetty", "account", account], None)?;
        let mut refresh_token = match String::from_utf8(std::mem::take(&mut *output)) {
            Ok(token) => Zeroizing::new(token),
            Err(error) => {
                let _invalid = Zeroizing::new(error.into_bytes());
                anyhow::bail!("The desktop keyring returned an invalid Syncjetty credential; reconnect this account.");
            }
        };
        // secret-tool writes one record terminator, which is not part of the secret.
        if refresh_token.ends_with('\n') { refresh_token.pop(); }
        if refresh_token.ends_with('\r') { refresh_token.pop(); }
        validate_secret(&refresh_token)?;
        Ok(Credentials { access_token: String::new(), refresh_token: std::mem::take(&mut *refresh_token) })
    }

    fn save(&self, account: &str, credentials: &Credentials) -> anyhow::Result<()> {
        validate_account(account)?;
        validate_secret(&credentials.refresh_token)?;
        secret_tool(&["store", "--label=Syncjetty Google Drive", "application", "syncjetty", "account", account], Some(&credentials.refresh_token))?;
        Ok(())
    }

    fn remove(&self, account: &str) -> anyhow::Result<()> {
        use gtk::{gio, glib::{self, variant::ToVariant}};
        validate_account(account)?;
        // SearchItems distinguishes an already-removed credential from a locked
        // or unavailable service; secret-tool's exit status cannot do that.
        let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
            .map_err(|_| anyhow::anyhow!("Cannot reach the desktop Secret Service; account removal remains staged"))?;
        let attributes = HashMap::from([("application", "syncjetty"), ("account", account)]);
        let items = connection.call_sync(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", "org.freedesktop.Secret.Service", "SearchItems", Some(&(attributes,).to_variant()), None::<&glib::VariantTy>, gio::DBusCallFlags::NONE, 30_000, None::<&gio::Cancellable>)
            .map_err(|_| anyhow::anyhow!("Secret Service search failed; unlock the keyring and retry disconnect"))?;
        anyhow::ensure!(items.n_children() == 2 && items.child_value(1).n_children() == 0, "Selected credentials are locked; unlock the keyring and retry disconnect");
        for item in items.child_value(0).iter() {
            let path = item.str().ok_or_else(|| anyhow::anyhow!("Invalid Secret Service item identity"))?;
            let response = connection.call_sync(Some("org.freedesktop.secrets"), path, "org.freedesktop.Secret.Item", "Delete", None::<&glib::Variant>, None::<&glib::VariantTy>, gio::DBusCallFlags::NONE, 30_000, None::<&gio::Cancellable>)
                .map_err(|_| anyhow::anyhow!("Secret Service removal did not finish; account remains staged, retry disconnect"))?;
            anyhow::ensure!(response.n_children() == 1 && response.child_value(0).str() == Some("/"), "Keyring requires approval; unlock it and retry disconnect. Cached contents remain retained");
        }
        Ok(())
    }
}

fn validate_account(account: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_id(account), "Cannot address the desktop keyring with an invalid Google account identifier");
    Ok(())
}

fn validate_secret(secret: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!secret.is_empty() && secret.len() <= MAX_SECRET && !secret.chars().any(char::is_control),
        "The desktop keyring credential is missing or invalid; reconnect this account");
    Ok(())
}

fn secret_tool(args: &[&str], secret: Option<&str>) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    let mut child = ProcessCommand::new("secret-tool").args(args)
        .stdin(if secret.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        .map_err(|_| anyhow::anyhow!("Cannot open the desktop Secret Service. Install secret-tool (libsecret), run a desktop keyring service, and unlock it; Syncjetty does not store credentials in plaintext."))?;
    let deadline = Instant::now() + KEYRING_TIMEOUT;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        let result = stdout.take((MAX_SECRET + 3) as u64).read_to_end(&mut bytes);
        let _ = out_tx.send((result, bytes));
    });
    // Capture bounded diagnostics but never propagate raw helper output: it can
    // contain secret material or untrusted D-Bus service text.
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        let _ = stderr.take(4097).read_to_end(&mut bytes);
        let _ = err_tx.send(bytes);
    });
    let (input_tx, input_rx) = mpsc::channel();
    if let Some(secret) = secret {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let secret = Zeroizing::new(secret.as_bytes().to_vec());
        std::thread::spawn(move || {
            let result = stdin.write_all(&secret);
            drop(stdin);
            let _ = input_tx.send(result);
        });
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("Desktop keyring access timed out or failed. Start/unlock the Secret Service and retry; no plaintext credential was saved.");
            }
        }
    };
    // Also bound inherited pipes; an unexpectedly lingering helper cannot block
    // the engine indefinitely after secret-tool has exited.
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let (read_result, output) = out_rx.recv_timeout(remaining())
        .map_err(|_| anyhow::anyhow!("Desktop keyring did not finish returning credentials; unlock it and retry"))?;
    let _diagnostics = err_rx.recv_timeout(remaining())
        .map_err(|_| anyhow::anyhow!("Desktop keyring did not finish responding; unlock it and retry"))?;
    anyhow::ensure!(status.success(), "Desktop keyring access failed. Unlock the Secret Service and retry; if this account has no saved credential, reconnect it. No plaintext fallback is used.");
    anyhow::ensure!(read_result.is_ok() && output.len() <= MAX_SECRET + 2,
        "Desktop keyring returned an invalid or oversized credential; reconnect this account");
    if secret.is_some() {
        anyhow::ensure!(input_rx.recv_timeout(remaining()).is_ok_and(|result| result.is_ok()),
            "Could not send credentials securely to the desktop keyring; unlock it and retry");
    }
    Ok(output)
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use serde_json::{Value, json};

    struct Step {
        method: &'static str,
        path: &'static str,
        condition: Option<&'static str>,
        body: Option<Value>,
        bytes: Option<Vec<u8>>,
        query: Vec<(&'static str, &'static str)>,
        status: u16,
        headers: Vec<(&'static str, String)>,
        response: Value,
        response_delay: Duration,
    }

    fn step(method: &'static str, path: &'static str, response: Value) -> Step {
        Step { method, path, condition: None, body: None, bytes: None, query: vec![], status: 200, headers: vec![], response, response_delay: Duration::ZERO }
    }

    async fn transport(mut steps: Vec<Step>) -> (Google, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/upload/drive/v3", listener.local_addr().unwrap());
        let session = format!("{endpoint}/files?upload_id=controlled-session");
        for step in &mut steps {
            for (name, value) in &mut step.headers {
                if *name == "Location" { *value = session.clone(); }
            }
        }
        let server = tokio::spawn(async move {
            for step in steps {
                let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
                let mut request = Vec::new();
                let header_end = loop {
                    let mut bytes = [0; 4096];
                    let read = socket.read(&mut bytes).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&bytes[..read]);
                    if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") { break end + 4; }
                };
                let headers = String::from_utf8(request[..header_end].to_vec()).unwrap();
                let mut lines = headers.lines();
                let first = lines.next().unwrap();
                let mut parts = first.split_whitespace();
                assert_eq!(parts.next(), Some(step.method));
                let target = parts.next().unwrap();
                assert_eq!(target.split('?').next(), Some(step.path));
                let headers: std::collections::HashMap<_, _> = lines.filter_map(|line| line.split_once(':'))
                    .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned())).collect();
                assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer controlled-account"));
                assert_eq!(headers.get("if-match").map(String::as_str), step.condition);
                let url = Url::parse(&format!("http://controlled{target}")).unwrap();
                let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                for (key, value) in step.query { assert_eq!(query.get(key).map(String::as_str), Some(value), "query {key}"); }
                if !step.path.ends_with("generateIds") && !(step.method == "PUT" && step.condition.is_none()) {
                    assert_eq!(query.get("supportsAllDrives").map(String::as_str), Some("true"));
                }
                if step.method == "GET" && !step.path.ends_with("generateIds") && !step.path.ends_with("/files") {
                    assert_eq!(query.get("fields").map(String::as_str), Some(REMOTE_V2_FIELDS));
                }
                if step.method == "PUT" && step.condition.is_some() {
                    assert_eq!(query.get("uploadType").map(String::as_str), Some("media"));
                    assert_eq!(query.get("fields").map(String::as_str), Some(REMOTE_V2_FIELDS));
                    assert!(!headers.contains_key("content-range"));
                }
                let length = headers.get("content-length").map(|length| length.parse::<usize>().unwrap()).unwrap_or(0);
                while request.len() - header_end < length {
                    let mut bytes = [0; 8192];
                    let read = socket.read(&mut bytes).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&bytes[..read]);
                }
                let body = &request[header_end..header_end + length];
                if let Some(expected) = step.body { assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), expected); }
                if let Some(expected) = step.bytes { assert_eq!(body, expected); }
                tokio::time::sleep(step.response_delay).await;
                let body = if step.status == 204 { Vec::new() } else { serde_json::to_vec(&step.response).unwrap() };
                let mut response = format!("HTTP/1.1 {} Controlled\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", step.status, body.len());
                for (name, value) in step.headers { response.push_str(&format!("{name}: {value}\r\n")); }
                response.push_str("\r\n");
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
            }
        });
        (Google { resource_keys: Mutex::new(HashMap::new()), client: Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(5)).build().unwrap(),
        upload_client: Google::upload_client_builder().no_proxy().build().unwrap(),
        upload_idle_timeout: UPLOAD_IDLE_TIMEOUT,
        client_id: None, client_secret: None, endpoint: Some(endpoint), drive_v2_url: DRIVE_V2_URL.into(), }, server)
    }

    fn credentials() -> Credentials {
        Credentials { access_token: "controlled-account".into(), refresh_token: "controlled-refresh".into() }
    }

    fn file_metadata(id: &str, version: &str, folder: bool) -> Value {
        json!({"id": id, "name": if folder { "folder" } else { "note.txt" },
            "mimeType": if folder { "application/vnd.google-apps.folder" } else { "text/plain" },
            "parents": ["parent"], "version": version, "size": if folder { Value::Null } else { json!("3") },
            "trashed": false, "sha256Checksum": if folder { Value::Null } else { json!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") },
            "capabilities": {"canEdit": true, "canModifyContent": true, "canAddChildren": folder}})
    }

    fn v2_metadata(id: &str, version: &str, folder: bool) -> Value {
        let mut metadata = file_metadata(id, version, folder);
        let object = metadata.as_object_mut().unwrap();
        let name = object.remove("name").unwrap();
        object.insert("title".into(), name);
        let size = object.remove("size").unwrap();
        object.insert("fileSize".into(), size);
        object.remove("trashed");
        object.insert("labels".into(), json!({"trashed": false}));
        object.insert("parents".into(), json!([{"id": "parent"}]));
        object.insert("etag".into(), json!(format!("\"etag-{version}\"")));
        metadata
    }

    fn upload_request(create: bool) -> UploadRequest {
        UploadRequest { entry: Entry { shortcut: None, id: "reserved-id".into(), name: "note.txt".into(), mime_type: "text/plain".into(),
            parents: vec!["parent".into()], modified_time: None, size: Some("3".into()), version: if create { None } else { Some("7".into()) }, content_revision: None, access: None },
            expected_revision: if create { None } else { Some("\"etag-7\"".into()) } }
    }

    #[tokio::test]
    async fn inspect_preserves_real_version_validator_and_capabilities() {
        let get = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let (google, server) = transport(vec![get]).await;
        let remote = google.inspect(&credentials(), "reserved-id").await.unwrap();
        assert_eq!(remote.entry.version.as_deref(), Some("7"));
        assert_eq!(remote.revision, "\"etag-7\"");
        assert!(remote.can_edit);
        assert!(!remote.can_add_children);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn reserved_file_create_uses_exact_identity_parent_and_verified_bytes() {
        let reserve = step("GET", "/upload/drive/v3/files/generateIds", json!({"ids": ["reserved-id"], "space": "drive"}));
        let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
        let mut initiate = step("POST", "/upload/drive/v3/files", Value::Null);
        initiate.body = Some(json!({"id":"reserved-id", "name":"note.txt", "mimeType":"text/plain", "parents":["parent"]}));
        initiate.headers.push(("Location", String::new()));
        let mut finish = step("PUT", "/upload/drive/v3/files", file_metadata("reserved-id", "1", false));
        finish.bytes = Some(b"abc".to_vec());
        let after = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "1", false));
        let (google, server) = transport(vec![reserve, parent, initiate, finish, after]).await;
        assert_eq!(google.reserve_id(&credentials()).await.unwrap(), "reserved-id");
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let remote = google.upload(&credentials(), &upload_request(true), &source).await.unwrap();
        assert_eq!(remote.entry.id, "reserved-id");
        assert_eq!(remote.entry.parents, ["parent"]);
        assert_eq!(remote.revision, "\"etag-1\"");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_update_rejects_stale_commit_without_unconditional_retry() {
        let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", json!({"error":{"errors":[{"reason":"conditionNotMet"}]}}));
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(b"abc".to_vec());
        finish.status = 412;
        let (google, server) = transport(vec![current, finish]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        assert!(matches!(google.upload(&credentials(), &upload_request(false), &source).await, Err(ProviderError::Conflict)));
        assert_eq!(tokio::fs::read(source).await.unwrap(), b"abc");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn folder_create_uses_json_without_opening_a_content_source() {
        let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
        let mut create = step("POST", "/upload/drive/v3/files", file_metadata("reserved-id", "1", true));
        create.body = Some(json!({"id":"reserved-id", "name":"folder", "mimeType":"application/vnd.google-apps.folder", "parents":["parent"]}));
        let after = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "1", true));
        let (google, server) = transport(vec![parent, create, after]).await;
        let mut request = upload_request(true);
        request.entry.name = "folder".into();
        request.entry.mime_type = "application/vnd.google-apps.folder".into();
        request.entry.size = None;
        let remote = google.upload(&credentials(), &request, Path::new("/not-a-content-source")).await.unwrap();
        assert!(remote.entry.is_folder());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn missing_or_weak_validators_hold_instead_of_inventing_a_revision() {
        for validator in [None, Some("W/\"weak\"")] {
            let mut metadata = v2_metadata("reserved-id", "7", false);
            metadata["etag"] = validator.map_or(Value::Null, |value| json!(value));
            let get = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
            let (google, server) = transport(vec![get]).await;
            assert!(matches!(google.inspect(&credentials(), "reserved-id").await, Err(ProviderError::Configuration(_))));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn octet_stream_create_accepts_only_verified_ordinary_mime_normalization() {
        for (mime, changed_field, succeeds) in [
            ("text/plain", None, true),
            ("application/vnd.google-apps.document", None, false),
            ("", None, false),
            ("text/plain", Some("sha256Checksum"), false),
            ("text/plain", Some("name"), false),
            ("text/plain", Some("parents"), false),
            ("text/plain", Some("version"), false),
            ("text/plain", Some("size"), false),
        ] {
            let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
            let mut initiate = step("POST", "/upload/drive/v3/files", Value::Null);
            initiate.headers.push(("Location", String::new()));
            let mut metadata = file_metadata("reserved-id", "1", false);
            metadata["mimeType"] = json!(mime);
            let finish = step("PUT", "/upload/drive/v3/files", metadata);
            let mut metadata = v2_metadata("reserved-id", "1", false);
            metadata["mimeType"] = json!(mime);
            match changed_field {
                Some("sha256Checksum") => metadata["sha256Checksum"] = json!("0".repeat(64)),
                Some("name") => metadata["title"] = json!("other.txt"),
                Some("parents") => metadata["parents"] = json!([{"id":"other"}]),
                Some("version") => metadata["version"] = json!("2"),
                Some("size") => metadata["fileSize"] = json!("4"),
                _ => {},
            }
            let after = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
            let (google, server) = transport(vec![parent, initiate, finish, after]).await;
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("pending");
            tokio::fs::write(&source, b"abc").await.unwrap();
            let mut request = upload_request(true);
            request.entry.mime_type = "application/octet-stream".into();
            let result = google.upload(&credentials(), &request, &source).await;
            assert_eq!(result.is_ok(), succeeds, "mime={mime}, changed={changed_field:?}");
            if let Ok(remote) = result { assert_eq!(remote.entry.mime_type, "text/plain"); }
            assert_eq!(tokio::fs::read(source).await.unwrap(), b"abc");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn existing_octet_stream_update_requires_exact_mime() {
        let mut metadata = v2_metadata("reserved-id", "7", false);
        metadata["mimeType"] = json!("application/octet-stream");
        let current = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "8", false));
        finish.condition = Some("\"etag-7\"");
        let (google, server) = transport(vec![current, finish]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let mut request = upload_request(false);
        request.entry.mime_type = "application/octet-stream".into();
        assert!(matches!(google.upload(&credentials(), &request, &source).await, Err(ProviderError::Conflict)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_streaming_upload_outlasts_metadata_read_timeout() {
        let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "8", false));
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(b"abc".to_vec());
        finish.response_delay = Duration::from_millis(100);
        let (mut google, server) = transport(vec![current, finish]).await;
        google.client = Client::builder().no_proxy().read_timeout(Duration::from_millis(20)).build().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let remote = google.upload(&credentials(), &upload_request(false), &source).await.unwrap();
        assert_eq!(remote.entry.version.as_deref(), Some("8"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_update_recovers_when_response_headers_stall() {
        let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "8", false));
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(b"abc".to_vec());
        finish.response_delay = Duration::from_millis(150);
        let (mut google, server) = transport(vec![current, finish]).await;
        google.upload_idle_timeout = Duration::from_millis(40);
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let result = tokio::time::timeout(Duration::from_millis(100), google.upload(&credentials(), &upload_request(false), &source)).await.unwrap();
        assert!(matches!(result, Err(ProviderError::Unavailable)));
        assert_eq!(tokio::fs::read(&source).await.unwrap(), b"abc");
        server.abort();
    }

    #[tokio::test]
    async fn conditional_update_uses_exact_etag_not_output_only_version() {
        let mut metadata = v2_metadata("reserved-id", "8", false);
        metadata["etag"] = json!("\"etag-7\"");
        let current = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "9", false));
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(b"abc".to_vec());
        let (google, server) = transport(vec![current, finish]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let remote = google.upload(&credentials(), &upload_request(false), &source).await.unwrap();
        assert_eq!(remote.entry.version.as_deref(), Some("9"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_update_never_adopts_changed_etag_with_same_visible_metadata() {
        let mut metadata = v2_metadata("reserved-id", "7", false);
        metadata["etag"] = json!("\"changed-etag\"");
        let current = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
        let (google, server) = transport(vec![current]).await;
        assert!(matches!(google.upload(&credentials(), &upload_request(false), Path::new("/not-opened")).await, Err(ProviderError::Conflict)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_update_returns_only_verified_completed_metadata() {
        let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "8", false));
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(b"abc".to_vec());
        let (google, server) = transport(vec![current, finish]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        let remote = google.upload(&credentials(), &upload_request(false), &source).await.unwrap();
        assert_eq!(remote.entry.version.as_deref(), Some("8"));
        assert_eq!(remote.revision, "\"etag-8\"");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn large_conditional_update_streams_one_request_and_verifies_contents() {
        let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
        let mut bytes = vec![b'x'; UPLOAD_CHUNK];
        bytes.push(b'z');
        let mut metadata = v2_metadata("reserved-id", "8", false);
        metadata["fileSize"] = json!(bytes.len().to_string());
        metadata["sha256Checksum"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", metadata);
        finish.condition = Some("\"etag-7\"");
        finish.bytes = Some(bytes.clone());
        let (google, server) = transport(vec![current, finish]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, &bytes).await.unwrap();
        let mut request = upload_request(false);
        request.entry.size = Some(bytes.len().to_string());
        let remote = google.upload(&credentials(), &request, &source).await.unwrap();
        assert_eq!(remote.entry.version.as_deref(), Some("8"));
        assert_eq!(tokio::fs::read(source).await.unwrap(), bytes);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn zero_byte_create_commits_and_verifies_empty_contents() {
        let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
        let mut initiate = step("POST", "/upload/drive/v3/files", Value::Null);
        initiate.headers.push(("Location", String::new()));
        let mut metadata = file_metadata("reserved-id", "1", false);
        metadata["size"] = json!("0");
        metadata["sha256Checksum"] = json!("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        let mut finish = step("PUT", "/upload/drive/v3/files", metadata);
        finish.bytes = Some(vec![]);
        let mut metadata = v2_metadata("reserved-id", "1", false);
        metadata["fileSize"] = json!("0");
        metadata["sha256Checksum"] = json!("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        let after = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
        let (google, server) = transport(vec![parent, initiate, finish, after]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"").await.unwrap();
        let mut request = upload_request(true);
        request.entry.size = Some("0".into());
        let remote = google.upload(&credentials(), &request, &source).await.unwrap();
        assert_eq!(remote.entry.size.as_deref(), Some("0"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn changed_contents_are_not_reported_as_successful_upload() {
        let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
        let mut initiate = step("POST", "/upload/drive/v3/files", Value::Null);
        initiate.headers.push(("Location", String::new()));
        let mut metadata = file_metadata("reserved-id", "1", false);
        metadata["sha256Checksum"] = json!("0000000000000000000000000000000000000000000000000000000000000000");
        let finish = step("PUT", "/upload/drive/v3/files", metadata);
        let mut metadata = v2_metadata("reserved-id", "1", false);
        metadata["sha256Checksum"] = json!("0000000000000000000000000000000000000000000000000000000000000000");
        let after = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
        let (google, server) = transport(vec![parent, initiate, finish, after]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        assert!(matches!(google.upload(&credentials(), &upload_request(true), &source).await, Err(ProviderError::Conflict)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn create_completion_cannot_borrow_a_later_versions_validator() {
        let parent = step("GET", "/upload/drive/v3/files/parent", v2_metadata("parent", "2", true));
        let mut initiate = step("POST", "/upload/drive/v3/files", Value::Null);
        initiate.headers.push(("Location", String::new()));
        let finish = step("PUT", "/upload/drive/v3/files", file_metadata("reserved-id", "1", false));
        let after = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "2", false));
        let (google, server) = transport(vec![parent, initiate, finish, after]).await;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("pending");
        tokio::fs::write(&source, b"abc").await.unwrap();
        assert!(matches!(google.upload(&credentials(), &upload_request(true), &source).await, Err(ProviderError::Conflict)));
        assert_eq!(tokio::fs::read(source).await.unwrap(), b"abc");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn conditional_update_requires_completion_validator_version_and_hash() {
        for (field, value) in [("etag", Value::Null), ("etag", json!("W/\"weak\"")),
            ("version", json!("not-a-version")), ("sha256Checksum", Value::Null),
            ("sha256Checksum", json!("0000000000000000000000000000000000000000000000000000000000000000"))] {
            let current = step("GET", "/upload/drive/v3/files/reserved-id", v2_metadata("reserved-id", "7", false));
            let mut metadata = v2_metadata("reserved-id", "8", false);
            metadata[field] = value;
            let mut finish = step("PUT", "/upload/drive/v3/files/reserved-id", metadata);
            finish.condition = Some("\"etag-7\"");
            let (google, server) = transport(vec![current, finish]).await;
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("pending");
            tokio::fs::write(&source, b"abc").await.unwrap();
            assert!(google.upload(&credentials(), &upload_request(false), &source).await.is_err());
            assert_eq!(tokio::fs::read(source).await.unwrap(), b"abc");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn shared_drive_capabilities_block_writes_before_opening_source() {
        for (create, capability) in [(true, "canAddChildren"), (false, "canEdit"), (false, "canModifyContent")] {
            let id = if create { "parent" } else { "reserved-id" };
            let mut metadata = v2_metadata(id, if create { "2" } else { "7" }, create);
            metadata["capabilities"][capability] = json!(false);
            let path = if create { "/upload/drive/v3/files/parent" } else { "/upload/drive/v3/files/reserved-id" };
            let (google, server) = transport(vec![step("GET", path, metadata)]).await;
            assert!(matches!(google.upload(&credentials(), &upload_request(create), Path::new("/not-opened")).await,
                Err(ProviderError::PermissionDenied(_))));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn permission_missing_identity_and_duplicate_create_errors_remain_distinct() {
        for (status, reason) in [(403, "insufficientFilePermissions"), (404, "notFound"), (409, "conflict"), (403, "userRateLimitExceeded")] {
            let mut get = step("GET", "/upload/drive/v3/files/reserved-id", json!({"error":{"errors":[{"reason":reason}]}}));
            get.status = status;
            let (google, server) = transport(vec![get]).await;
            let result = google.inspect(&credentials(), "reserved-id").await;
            assert!(match status {
                403 if reason == "userRateLimitExceeded" => matches!(result, Err(ProviderError::Unavailable)),
                403 => matches!(result, Err(ProviderError::PermissionDenied(_))),
                404 => matches!(result, Err(ProviderError::NotFound)),
                409 => matches!(result, Err(ProviderError::Conflict)),
                _ => unreachable!(),
            });
            server.await.unwrap();
        }
    }

    fn namespace_metadata(folder: bool) -> Value {
        let mut metadata = v2_metadata("reserved-id", "7", folder);
        for capability in ["canRename", "canDelete", "canMoveItemWithinDrive"] {
            metadata["capabilities"][capability] = json!(true);
        }
        metadata["capabilities"]["canMoveItemOutOfDrive"] = json!(false);
        metadata
    }

    fn namespace_baseline(metadata: &Value) -> RemoteFile {
        serde_json::from_value::<V2Metadata>(metadata.clone()).unwrap().into_inspected("reserved-id").unwrap().remote
    }

    fn namespace_delete(status: u16) -> Step {
        let mut delete = step("DELETE", "/upload/drive/v3/files/reserved-id", Value::Null);
        delete.condition = Some("\"etag-7\"");
        delete.bytes = Some(vec![]);
        delete.status = status;
        delete
    }

    fn shortcut_metadata() -> Value {
        let mut metadata = namespace_metadata(false);
        metadata["mimeType"] = json!("application/vnd.google-apps.shortcut");
        metadata["shortcutDetails"] = json!({"targetId":"target-id", "targetMimeType":"text/plain", "targetResourceKey":"target-key"});
        metadata["fileSize"] = Value::Null;
        metadata["sha256Checksum"] = Value::Null;
        metadata["capabilities"]["canModifyContent"] = json!(false);
        metadata
    }

    #[tokio::test]
    async fn shortcut_namespace_mutations_condition_the_shortcut_identity_only() {
        for operation in ["rename", "move", "delete", "stale-delete", "stale-move"] {
            let metadata = shortcut_metadata();
            let baseline = namespace_baseline(&metadata);
            assert!(baseline.can_edit);
            let mut desired = baseline.entry.clone();
            desired.name = "renamed-shortcut".into();
            let deleting = operation.ends_with("delete");
            let moving = operation.ends_with("move");
            let mut steps = vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone())];
            if moving {
                desired.parents = vec!["destination".into()];
                steps.push(step("GET", "/upload/drive/v3/files/destination", v2_metadata("destination", "2", true)));
            }
            let mut mutation = if deleting { namespace_delete(204) } else {
                let mut updated = metadata.clone();
                updated["title"] = json!(desired.name);
                updated["parents"] = json!([{"id":desired.parents[0]}]);
                updated["etag"] = json!("\"etag-8\"");
                let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", updated);
                patch.condition = Some("\"etag-7\"");
                patch.body = Some(json!({"title":desired.name}));
                if moving { patch.query.extend([("addParents", "destination"), ("removeParents", "parent")]); }
                patch
            };
            if operation.starts_with("stale") { mutation.status = 412; mutation.response = json!({}); }
            steps.push(mutation);
            let (google, server) = transport(steps).await;
            let result = google.mutate_namespace(&credentials(), &baseline, if deleting { None } else { Some(&desired) }).await;
            if operation.starts_with("stale") { assert!(matches!(result, Err(ProviderError::Conflict))); }
            else if deleting { assert_eq!(result.unwrap(), None); }
            else {
                let updated = result.unwrap().unwrap();
                assert_eq!(updated.entry.shortcut, baseline.entry.shortcut);
                assert_eq!(updated.entry.id, baseline.entry.id);
                assert_eq!(updated.entry.parents, desired.parents);
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn shortcut_target_drift_holds_preflight_and_mutation_completion() {
        for phase in ["preflight", "completion", "desired"] {
            for field in ["targetId", "targetMimeType", "targetResourceKey"] {
                let metadata = shortcut_metadata();
                let baseline = namespace_baseline(&metadata);
                let mut desired = baseline.entry.clone();
                desired.name = "renamed-shortcut".into();
                let mut changed = metadata.clone();
                changed["shortcutDetails"][field] = json!(if field == "targetMimeType" { "text/html" } else { "changed-id" });
                let steps = match phase {
                    "preflight" => vec![step("GET", "/upload/drive/v3/files/reserved-id", changed)],
                    "completion" => {
                        changed["title"] = json!(desired.name);
                        let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", changed);
                        patch.condition = Some("\"etag-7\"");
                        patch.body = Some(json!({"title":desired.name}));
                        vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), patch]
                    }
                    "desired" => {
                        desired.shortcut = serde_json::from_value(changed["shortcutDetails"].clone()).unwrap();
                        vec![]
                    }
                    _ => unreachable!(),
                };
                let (google, server) = transport(steps).await;
                let result = google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await;
                assert!(matches!(result, Err(ProviderError::Conflict | ProviderError::InvalidResponse)), "{phase}/{field}");
                server.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn deletion_inspection_preserves_trash_and_ordinary_inspect_rejects_it() {
        let mut metadata = namespace_metadata(false);
        metadata["labels"]["trashed"] = json!(true);
        let (google, server) = transport(vec![
            step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone()),
            step("GET", "/upload/drive/v3/files/reserved-id", metadata),
        ]).await;
        let reviewed = google.inspect_deletion(&credentials(), "reserved-id").await.unwrap();
        assert!(reviewed.trashed);
        assert_eq!(reviewed.file.revision, "\"etag-7\"");
        assert_eq!(reviewed.file.entry.name, "note.txt");
        assert!(matches!(google.inspect(&credentials(), "reserved-id").await, Err(ProviderError::NotFound)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn deletion_conflict_permanently_deletes_reviewed_trashed_or_moved_edited_file() {
        for trashed in [false, true] {
            let mut metadata = namespace_metadata(false);
            metadata["labels"]["trashed"] = json!(trashed);
            metadata["title"] = json!("edited.txt");
            metadata["parents"] = json!([{"id":"moved-parent"}]);
            metadata["capabilities"]["canEdit"] = json!(false);
            metadata["capabilities"]["canModifyContent"] = json!(false);
            metadata["capabilities"]["canTrash"] = json!(false);
            let (google, server) = transport(vec![
                step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone()),
                step("GET", "/upload/drive/v3/files/reserved-id", metadata), namespace_delete(204),
            ]).await;
            let reviewed = google.inspect_deletion(&credentials(), "reserved-id").await.unwrap();
            assert_eq!(reviewed.trashed, trashed);
            assert_eq!(reviewed.file.entry.name, "edited.txt");
            assert_eq!(reviewed.file.entry.parents, ["moved-parent"]);
            google.delete_conflict_file(&credentials(), &reviewed).await.unwrap();
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn deletion_conflict_rejects_stale_review_and_missing_or_weak_etags() {
        for case in ["revision", "name", "parent", "content", "trash", "missing-etag", "weak-etag", "404"] {
            let metadata = namespace_metadata(false);
            let mut current = metadata.clone();
            match case {
                "revision" => current["etag"] = json!("\"changed\""),
                "name" => current["title"] = json!("other.txt"),
                "parent" => current["parents"] = json!([{"id":"other"}]),
                "content" => current["sha256Checksum"] = json!("0".repeat(64)),
                "trash" => current["labels"]["trashed"] = json!(true),
                "missing-etag" => current["etag"] = Value::Null,
                "weak-etag" => current["etag"] = json!("W/\"weak\""),
                "404" => {},
                _ => unreachable!(),
            }
            let mut revalidate = step("GET", "/upload/drive/v3/files/reserved-id", current);
            if case == "404" { revalidate.status = 404; }
            let (google, server) = transport(vec![
                step("GET", "/upload/drive/v3/files/reserved-id", metadata), revalidate,
            ]).await;
            let reviewed = google.inspect_deletion(&credentials(), "reserved-id").await.unwrap();
            let result = google.delete_conflict_file(&credentials(), &reviewed).await;
            assert!(match case {
                "missing-etag" | "weak-etag" => matches!(result, Err(ProviderError::Configuration(_))),
                "404" => matches!(result, Err(ProviderError::NotFound)),
                _ => matches!(result, Err(ProviderError::Conflict)),
            }, "{case}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn deletion_conflict_requires_delete_permission_without_trash_substitution() {
        for trashed in [false, true] {
            let mut metadata = namespace_metadata(false);
            metadata["labels"]["trashed"] = json!(trashed);
            metadata["capabilities"]["canDelete"] = json!(false);
            metadata["capabilities"]["canTrash"] = json!(true);
            metadata["capabilities"]["canRemoveMyDrive"] = json!(true);
            let (google, server) = transport(vec![
                step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone()),
                step("GET", "/upload/drive/v3/files/reserved-id", metadata),
            ]).await;
            let reviewed = google.inspect_deletion(&credentials(), "reserved-id").await.unwrap();
            assert!(matches!(google.delete_conflict_file(&credentials(), &reviewed).await,
                Err(ProviderError::PermissionDenied(_))));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn deletion_conflict_delete_errors_never_become_success() {
        for status in [403, 404, 412, 500, 200] {
            let mut metadata = namespace_metadata(false);
            metadata["labels"]["trashed"] = json!(true);
            let mut delete = namespace_delete(status);
            delete.response = json!({"error":{"errors":[{"reason":"insufficientFilePermissions"}]}});
            let (google, server) = transport(vec![
                step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone()),
                step("GET", "/upload/drive/v3/files/reserved-id", metadata), delete,
            ]).await;
            let reviewed = google.inspect_deletion(&credentials(), "reserved-id").await.unwrap();
            let result = google.delete_conflict_file(&credentials(), &reviewed).await;
            assert!(match status {
                403 => matches!(result, Err(ProviderError::PermissionDenied(_))),
                404 => matches!(result, Err(ProviderError::NotFound)),
                412 => matches!(result, Err(ProviderError::Conflict)),
                500 => matches!(result, Err(ProviderError::Unavailable)),
                200 => matches!(result, Err(ProviderError::InvalidResponse)),
                _ => unreachable!(),
            }, "{status}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn deletion_conflict_never_inspects_or_deletes_folders_as_ordinary_files() {
        for mime in ["application/vnd.google-apps.folder", "application/vnd.google-apps.shortcut", "application/vnd.google-apps.document"] {
            let mut metadata = namespace_metadata(true);
            metadata["mimeType"] = json!(mime);
            let baseline = DeletionRemote { file: namespace_baseline(&metadata), trashed: false };
            let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata)]).await;
            assert!(matches!(google.inspect_deletion(&credentials(), "reserved-id").await,
                Err(ProviderError::Configuration(_))));
            assert!(matches!(google.delete_conflict_file(&credentials(), &baseline).await,
                Err(ProviderError::Configuration(_))));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_rename_and_move_preserve_identity_contents_and_condition() {
        for moving in [false, true] {
            let mut metadata = namespace_metadata(false);
            metadata["capabilities"]["canEdit"] = json!(false);
            metadata["capabilities"]["canModifyContent"] = json!(false);
            let baseline = namespace_baseline(&metadata);
            let mut desired = baseline.entry.clone();
            desired.name = "renamed.txt".into();
            let mut steps = vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata.clone())];
            if moving {
                desired.parents = vec!["destination".into()];
                steps.push(step("GET", "/upload/drive/v3/files/destination", v2_metadata("destination", "2", true)));
                metadata["parents"] = json!([{"id":"destination"}]);
            }
            metadata["title"] = json!("renamed.txt");
            metadata["etag"] = json!("\"etag-8\"");
            metadata["version"] = json!("8");
            let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", metadata);
            patch.condition = Some("\"etag-7\"");
            patch.body = Some(json!({"title":"renamed.txt"}));
            patch.query.push(("fields", REMOTE_V2_FIELDS));
            if moving { patch.query.extend([("addParents", "destination"), ("removeParents", "parent")]); }
            steps.push(patch);
            let (google, server) = transport(steps).await;
            let updated = google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await.unwrap().unwrap();
            assert_eq!(updated.entry.id, "reserved-id");
            assert_eq!(updated.entry.name, "renamed.txt");
            assert_eq!(updated.entry.parents, desired.parents);
            assert_eq!(updated.entry.content_revision, baseline.entry.content_revision);
            assert_eq!(updated.entry.size.as_deref(), Some("3"));
            assert_eq!(updated.revision, "\"etag-8\"");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_permissions_are_specific_to_rename_move_and_permanent_delete() {
        for capability in ["canRename", "canMoveItemWithinDrive", "canAddChildren", "canDelete"] {
            let mut metadata = namespace_metadata(false);
            let mut parent = v2_metadata("destination", "2", true);
            if capability == "canAddChildren" { parent["capabilities"][capability] = json!(false); }
            else { metadata["capabilities"][capability] = json!(false); }
            metadata["capabilities"]["canTrash"] = json!(true);
            metadata["capabilities"]["canRemoveMyDrive"] = json!(true);
            let baseline = namespace_baseline(&metadata);
            let mut desired = baseline.entry.clone();
            desired.name = "renamed.txt".into();
            let mut steps = vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata)];
            if matches!(capability, "canMoveItemWithinDrive" | "canAddChildren") {
                desired.parents = vec!["destination".into()];
                steps.push(step("GET", "/upload/drive/v3/files/destination", parent));
            }
            let (google, server) = transport(steps).await;
            let desired = if capability == "canDelete" { None } else { Some(&desired) };
            assert!(matches!(google.mutate_namespace(&credentials(), &baseline, desired).await, Err(ProviderError::PermissionDenied(_))), "{capability}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_cross_drive_move_requires_source_move_out_permission() {
        let mut metadata = namespace_metadata(false);
        metadata["driveId"] = json!("source-drive");
        let baseline = namespace_baseline(&metadata);
        let mut desired = baseline.entry.clone();
        desired.parents = vec!["destination".into()];
        let mut parent = v2_metadata("destination", "2", true);
        parent["driveId"] = json!("other-drive");
        let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata),
            step("GET", "/upload/drive/v3/files/destination", parent)]).await;
        assert!(matches!(google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await, Err(ProviderError::PermissionDenied(_))));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn namespace_permanent_delete_does_not_require_edit_or_trash_permission() {
        let mut metadata = namespace_metadata(false);
        metadata["capabilities"]["canEdit"] = json!(false);
        metadata["capabilities"]["canModifyContent"] = json!(false);
        metadata["capabilities"]["canTrash"] = json!(false);
        let baseline = namespace_baseline(&metadata);
        let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), namespace_delete(204)]).await;
        assert_eq!(google.mutate_namespace(&credentials(), &baseline, None).await.unwrap(), None);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn namespace_stale_preconditions_and_uncertain_disappearance_never_succeed() {
        for deleting in [false, true] {
            for status in [403, 404, 412, 500] {
                let metadata = namespace_metadata(false);
                let baseline = namespace_baseline(&metadata);
                let mut desired = baseline.entry.clone();
                desired.name = "renamed.txt".into();
                let mut mutation = if deleting { namespace_delete(status) } else {
                    let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", json!({}));
                    patch.condition = Some("\"etag-7\"");
                    patch.body = Some(json!({"title":"renamed.txt"}));
                    patch.status = status;
                    patch
                };
                mutation.response = json!({"error":{"errors":[{"reason":"insufficientFilePermissions"}]}});
                let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), mutation]).await;
                let result = google.mutate_namespace(&credentials(), &baseline, if deleting { None } else { Some(&desired) }).await;
                assert!(match status {
                    403 => matches!(result, Err(ProviderError::PermissionDenied(_))),
                    404 => matches!(result, Err(ProviderError::NotFound)),
                    412 => matches!(result, Err(ProviderError::Conflict)),
                    500 => matches!(result, Err(ProviderError::Unavailable)),
                    _ => unreachable!(),
                });
                server.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn namespace_revalidation_holds_changed_missing_or_unvalidated_baselines() {
        for case in ["revision", "name", "parent", "content", "missing-etag", "weak-etag", "404"] {
            let mut metadata = namespace_metadata(false);
            let baseline = namespace_baseline(&metadata);
            match case {
                "revision" => metadata["etag"] = json!("\"changed\""),
                "name" => metadata["title"] = json!("other.txt"),
                "parent" => metadata["parents"] = json!([{"id":"other"}]),
                "content" => metadata["sha256Checksum"] = json!("0".repeat(64)),
                "missing-etag" => metadata["etag"] = Value::Null,
                "weak-etag" => metadata["etag"] = json!("W/\"weak\""),
                "404" => {},
                _ => unreachable!(),
            }
            let mut current = step("GET", "/upload/drive/v3/files/reserved-id", metadata);
            if case == "404" { current.status = 404; }
            let (google, server) = transport(vec![current]).await;
            let result = google.mutate_namespace(&credentials(), &baseline, None).await;
            assert!(match case {
                "missing-etag" | "weak-etag" => matches!(result, Err(ProviderError::Configuration(_))),
                "404" => matches!(result, Err(ProviderError::NotFound)),
                _ => matches!(result, Err(ProviderError::Conflict)),
            }, "{case}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_invalid_desired_identity_type_name_and_parents_never_issue_requests() {
        let baseline = namespace_baseline(&namespace_metadata(false));
        for case in ["identity", "type", "empty", "dot", "slash", "nul", "long", "parents", "parent-id", "self-parent"] {
            let mut desired = baseline.entry.clone();
            match case {
                "identity" => desired.id = "another".into(),
                "type" => desired.mime_type = "application/vnd.google-apps.folder".into(),
                "empty" => desired.name.clear(),
                "dot" => desired.name = "..".into(),
                "slash" => desired.name = "a/b".into(),
                "nul" => desired.name = "a\0b".into(),
                "long" => desired.name = "a".repeat(256),
                "parents" => desired.parents.push("another".into()),
                "parent-id" => desired.parents = vec!["bad/id".into()],
                "self-parent" => desired.parents = vec![desired.id.clone()],
                _ => unreachable!(),
            }
            let (google, server) = transport(vec![]).await;
            assert!(matches!(google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await, Err(ProviderError::InvalidResponse)), "{case}");
            server.await.unwrap();
        }
        for revision in ["", "*", "W/\"weak\""] {
            let mut baseline = baseline.clone();
            baseline.revision = revision.into();
            let (google, server) = transport(vec![]).await;
            assert!(matches!(google.mutate_namespace(&credentials(), &baseline, None).await, Err(ProviderError::Configuration(_))));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_empty_and_nonempty_folders_are_held_without_permanent_delete() {
        for empty in [true, false] {
            let mut metadata = namespace_metadata(true);
            metadata["driveId"] = json!("shared-drive");
            let baseline = namespace_baseline(&metadata);
            let mut child = file_metadata("child", "2", false);
            child["parents"] = json!(["reserved-id"]);
            let files = if empty { json!([]) } else { json!([child]) };
            let listing = step("GET", "/upload/drive/v3/files", json!({"files":files,"incompleteSearch":false}));
            let (google, server) = transport(vec![listing, step("GET", "/upload/drive/v3/files/reserved-id", metadata)]).await;
            let page = google.list(&credentials(), "reserved-id", None).await.unwrap();
            assert_eq!(page.entries.is_empty(), empty);
            let result = google.mutate_namespace(&credentials(), &baseline, None).await;
            match result {
                Err(ProviderError::Configuration(message)) => {
                    assert!(message.contains("Drive cannot atomically guarantee emptiness"));
                    assert!(message.contains("concurrent children must not be recursively deleted"));
                }
                other => panic!("folder deletion must remain pending, got {other:?}"),
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn namespace_folder_rename_does_not_create_or_modify_contents() {
        let metadata = namespace_metadata(true);
        let baseline = namespace_baseline(&metadata);
        let mut desired = baseline.entry.clone();
        desired.name = "renamed-folder".into();
        let mut updated = metadata.clone();
        updated["title"] = json!("renamed-folder");
        updated["etag"] = json!("\"etag-8\"");
        updated["version"] = json!("8");
        let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", updated);
        patch.condition = Some("\"etag-7\"");
        patch.body = Some(json!({"title":"renamed-folder"}));
        let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), patch]).await;
        let updated = google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await.unwrap().unwrap();
        assert!(updated.entry.is_folder());
        assert_eq!(updated.entry.name, "renamed-folder");
        assert_eq!(updated.entry.id, "reserved-id");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn namespace_mutation_completion_must_preserve_identity_type_and_contents() {
        for field in ["id", "title", "parents", "mimeType", "fileSize", "sha256Checksum", "etag"] {
            let metadata = namespace_metadata(false);
            let baseline = namespace_baseline(&metadata);
            let mut desired = baseline.entry.clone();
            desired.name = "renamed.txt".into();
            let mut updated = metadata.clone();
            updated["title"] = json!("renamed.txt");
            match field {
                "id" => updated[field] = json!("other-id"),
                "title" => updated[field] = json!("other.txt"),
                "parents" => updated[field] = json!([{"id":"other-parent"}]),
                "mimeType" => updated[field] = json!("application/vnd.google-apps.folder"),
                "fileSize" => updated[field] = json!("4"),
                "sha256Checksum" => updated[field] = json!("0".repeat(64)),
                "etag" => updated[field] = Value::Null,
                _ => unreachable!(),
            }
            let mut patch = step("PATCH", "/upload/drive/v3/files/reserved-id", updated);
            patch.condition = Some("\"etag-7\"");
            patch.body = Some(json!({"title":"renamed.txt"}));
            let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), patch]).await;
            assert!(google.mutate_namespace(&credentials(), &baseline, Some(&desired)).await.is_err(), "{field}");
            server.await.unwrap();
        }
        let metadata = namespace_metadata(false);
        let baseline = namespace_baseline(&metadata);
        let (google, server) = transport(vec![step("GET", "/upload/drive/v3/files/reserved-id", metadata), namespace_delete(200)]).await;
        assert!(matches!(google.mutate_namespace(&credentials(), &baseline, None).await, Err(ProviderError::InvalidResponse)));
        server.await.unwrap();
    }
}

// Drive v2 returns its file validator in the JSON resource even when HTTP ETag
// is absent. Keep this validator paired with the same v2 metadata and PATCH.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameFileV2 {
    id: String,
    title: String,
    mime_type: String,
    parents: Vec<NameParentV2>,
    modified_date: Option<String>,
    file_size: Option<String>,
    version: Option<String>,
    sha256_checksum: Option<String>,
    md5_checksum: Option<String>,
    shortcut_details: Option<ShortcutDetails>,
    etag: Option<String>,
    labels: NameLabelsV2,
    capabilities: NameCapabilitiesV2,
}

#[derive(Deserialize)]
struct NameParentV2 { id: String }

#[derive(Deserialize)]
struct NameLabelsV2 { trashed: bool }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameCapabilitiesV2 {
    #[serde(default)]
    can_rename: bool,
    #[serde(default)]
    can_download: bool,
}

fn strong_etag(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1].iter().all(|byte| *byte == b'!' || (b'#'..=b'~').contains(byte))
}

async fn parse_name_metadata(response: Response, id: &str) -> Result<NameMetadata, ProviderError> {
    let file: NameFileV2 = metadata_json(response).await?;
    if file.id != id || file.labels.trashed || file.mime_type.is_empty()
        || file.shortcut_details.as_ref().is_some_and(|details| !valid_shortcut(details))
        || file.parents.iter().any(|parent| !valid_id(&parent.id)) {
        return Err(ProviderError::InvalidResponse);
    }
    Ok(NameMetadata {
        entry: Entry { shortcut: file.shortcut_details, content_revision: content_revision(&file.mime_type, file.sha256_checksum, file.md5_checksum),
        id: file.id, name: file.title, mime_type: file.mime_type,
        parents: file.parents.into_iter().map(|parent| parent.id).collect(),
        modified_time: file.modified_date, size: file.file_size, version: file.version,
        access: None, },
        can_rename: file.capabilities.can_rename,
        can_download: file.capabilities.can_download,
        revision: file.etag.filter(|value| strong_etag(value)),
    })
}

#[cfg(test)]
mod name_metadata_tests {
    use super::*;

    fn file(name: &str, etag: Option<&str>) -> String {
        serde_json::json!({
            "id":"held", "title":name, "mimeType":"text/plain", "parents":[{"id":"root"}],
            "modifiedDate":"2026-11-29T00:00:00.000Z", "fileSize":"7", "version":"1",
            "etag":etag, "labels":{"trashed":false},
            "capabilities":{"canRename":true,"canDownload":true}
        }).to_string()
    }

    pub(super) async fn server(replies: Vec<(u16, String)>) -> (Google, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let header_end = loop {
                    let mut chunk = [0; 4096];
                    let count = stream.read(&mut chunk).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&chunk[..count]);
                    if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") { break end + 4; }
                };
                let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
                let length = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(|value| value.trim().parse::<usize>().unwrap())).unwrap_or(0);
                while request.len() < header_end + length {
                    let mut chunk = [0; 4096];
                    let count = stream.read(&mut chunk).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&chunk[..count]);
                }
                requests.push(String::from_utf8(request).unwrap());
                let response = format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (Google { resource_keys: Mutex::new(HashMap::new()), client: Client::new(), upload_client: Google::upload_client_builder().build().unwrap(), upload_idle_timeout: UPLOAD_IDLE_TIMEOUT, endpoint: None, drive_v2_url: format!("http://{address}/drive/v2").into(), client_id: None, client_secret: None }, task)
    }

    fn credentials() -> Credentials {
        Credentials { access_token: "test".into(), refresh_token: String::new() }
    }

    #[tokio::test]
    async fn body_etag_without_header_conditions_v2_title_patch() {
        let (google, server) = server(vec![(200, file("same", Some("\"base\""))), (200, file("same", Some("\"base\""))), (200, file("changed", Some("\"next\"")))]).await;
        let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
        assert!(metadata.can_download && metadata.can_rename);
        assert_eq!(metadata.revision.as_deref(), Some("\"base\""));
        assert_eq!(metadata.entry.parents, vec!["root"]);
        assert_eq!(metadata.entry.size.as_deref(), Some("7"));
        assert_eq!(metadata.entry.version.as_deref(), Some("1"));
        assert_eq!(metadata.entry.modified_time.as_deref(), Some("2026-11-29T00:00:00.000Z"));
        let renamed = google.rename(&credentials(), &metadata, "changed").await.unwrap();
        assert_eq!(renamed.name, "changed");
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with("GET /drive/v2/files/held?"));
        assert!(requests[0].contains("supportsAllDrives=true"));
        assert!(requests[2].starts_with("PATCH /drive/v2/files/held?"));
        assert!(requests[2].contains("supportsAllDrives=true"));
        assert!(requests[2].to_ascii_lowercase().contains("if-match: \"base\"\r\n"));
        assert_eq!(requests[2].split("\r\n\r\n").nth(1).unwrap(), r#"{"title":"changed"}"#);
    }

    #[tokio::test]
    async fn missing_weak_or_malformed_etag_preserves_inspection_but_blocks_rename() {
        for etag in [None, Some(""), Some("W/\"weak\""), Some("*"), Some("1"), Some("\"bad\"tag\""), Some("\"bad\nheader\"")] {
            let (google, server) = server(vec![(200, file("same", etag))]).await;
            let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
            assert!(metadata.can_download && metadata.can_rename && metadata.revision.is_none());
            let error = google.rename(&credentials(), &metadata, "changed").await.unwrap_err();
            assert!(error.to_string().contains("inspection remains available"));
            assert_eq!(server.await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn changed_etag_without_visible_metadata_change_blocks_patch() {
        let (google, server) = server(vec![(200, file("same", Some("\"base\""))), (200, file("same", Some("\"concurrent\"")))]).await;
        let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
        assert!(matches!(google.rename(&credentials(), &metadata, "changed").await, Err(ProviderError::Conflict)));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn permission_removed_after_review_blocks_patch() {
        let mut denied: serde_json::Value = serde_json::from_str(&file("same", Some("\"base\""))).unwrap();
        denied["capabilities"]["canRename"] = false.into();
        let (google, server) = server(vec![(200, file("same", Some("\"base\""))), (200, denied.to_string())]).await;
        let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
        assert!(google.rename(&credentials(), &metadata, "changed").await.unwrap_err().to_string().contains("permission was removed"));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn failed_patch_never_retries_without_condition() {
        let (google, server) = server(vec![(200, file("same", Some("\"base\""))), (200, file("same", Some("\"base\""))), (500, "{}".into())]).await;
        let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
        assert!(matches!(google.rename(&credentials(), &metadata, "changed").await, Err(ProviderError::Unavailable)));
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].to_ascii_lowercase().contains("if-match: \"base\"\r\n"));
    }

    #[tokio::test]
    async fn stale_patch_precondition_fails_without_unconditional_retry() {
        let (google, server) = server(vec![(200, file("same", Some("\"base\""))), (200, file("same", Some("\"base\""))), (412, "{}".into())]).await;
        let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
        assert!(matches!(google.rename(&credentials(), &metadata, "changed").await, Err(ProviderError::Conflict)));
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].to_ascii_lowercase().contains("if-match: \"base\"\r\n"));
    }

    fn shortcut_file(name: &str, target: &str) -> String {
        let mut metadata: serde_json::Value = serde_json::from_str(&file(name, Some("\"base\""))).unwrap();
        metadata["mimeType"] = "application/vnd.google-apps.shortcut".into();
        metadata["shortcutDetails"] = serde_json::json!({"targetId":target,"targetMimeType":"text/plain","targetResourceKey":"target-key"});
        metadata["capabilities"]["canDownload"] = false.into();
        metadata.to_string()
    }

    #[tokio::test]
    async fn shortcut_rename_preserves_target_and_rejects_retargeting() {
        for changed in [false, true] {
            let target = if changed { "other-target" } else { "target-id" };
            let (google, task) = server(vec![(200, shortcut_file("same", "target-id")), (200, shortcut_file("same", "target-id")), (200, shortcut_file("changed", target))]).await;
            let metadata = google.name_metadata(&credentials(), "held").await.unwrap();
            assert!(metadata.entry.is_shortcut());
            assert!(!metadata.can_download);
            let result = google.rename(&credentials(), &metadata, "changed").await;
            if changed { assert!(matches!(result, Err(ProviderError::InvalidResponse))); }
            else { assert_eq!(result.unwrap().shortcut, metadata.entry.shortcut); }
            let requests = task.await.unwrap();
            assert!(requests[2].to_ascii_lowercase().contains("if-match: \"base\"\r\n"));
            assert_eq!(requests[2].split("\r\n\r\n").nth(1).unwrap(), r#"{"title":"changed"}"#);
        }
    }

    #[tokio::test]
    async fn shortcut_resource_keys_follow_reads_but_never_other_accounts() {
        let shortcut: NameFileV2 = serde_json::from_str(&shortcut_file("same", "target-id")).unwrap();
        let source = Entry { shortcut: shortcut.shortcut_details, id: "held".into(), name: "same".into(), mime_type: shortcut.mime_type,
            parents: vec!["root".into()], modified_time: None, size: None, version: None, content_revision: None, access: None };
        let target = serde_json::json!({"id":"target-id","name":"target.txt","mimeType":"text/plain","parents":[],"version":"1","size":"3","trashed":false,
            "sha256Checksum":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "capabilities":{"canDownload":true}}).to_string();
        let folder = serde_json::json!({"id":"folder-id","name":"folder","mimeType":"application/vnd.google-apps.folder","parents":[],"version":"1","trashed":false}).to_string();
        let (mut google, task) = server(vec![(200,target.clone()), (200,target.clone()), (200,"abc".into()), (200,target.clone()),
            (404,"{}".into()), (200,folder), (200,serde_json::json!({"files":[],"incompleteSearch":false}).to_string())]).await;
        google.endpoint = Some(google.drive_v2_url.to_string());
        let owner = Credentials { access_token: "owner-old".into(), refresh_token: "owner-refresh".into() };
        let resolved = google.shortcut_target(&owner, &source).await.unwrap();
        assert_eq!(resolved.id, "target-id");
        let renewed = Credentials { access_token: "owner-new".into(), refresh_token: "owner-refresh".into() };
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        google.download(&renewed, &resolved, &destination).await.unwrap();
        assert_eq!(tokio::fs::read(destination).await.unwrap(), b"abc");
        let other = Credentials { access_token: "other-account".into(), refresh_token: "other-refresh".into() };
        assert!(matches!(google.current_file(&other, "target-id").await, Err(ProviderError::NotFound)));
        let mut folder_source = source.clone();
        let details = folder_source.shortcut.as_mut().unwrap();
        details.target_id = "folder-id".into(); details.target_mime_type = "application/vnd.google-apps.folder".into();
        google.shortcut_target(&renewed, &folder_source).await.unwrap();
        google.list(&renewed, "folder-id", None).await.unwrap();
        let requests = task.await.unwrap();
        for (index, request) in requests.iter().enumerate() {
            let request = request.to_ascii_lowercase();
            assert!(request.contains("supportsallDrives=true".to_ascii_lowercase().as_str()));
            if index == 4 {
                assert!(request.contains("authorization: bearer other-account\r\n"));
                assert!(!request.contains("x-goog-drive-resource-keys:"));
            } else {
                let id = if index < 4 { "target-id" } else { "folder-id" };
                assert!(request.contains(&format!("x-goog-drive-resource-keys: {id}/target-key\r\n")));
                assert!(request.contains(if index == 0 { "authorization: bearer owner-old\r\n" } else { "authorization: bearer owner-new\r\n" }));
            }
        }
    }

    #[tokio::test]
    async fn shortcut_metadata_survives_inventory_and_change_log() {
        let source = serde_json::json!({"id":"held","name":"shortcut","mimeType":"application/vnd.google-apps.shortcut","parents":["root"],"trashed":false,
            "shortcutDetails":{"targetId":"target-id","targetMimeType":"text/plain","targetResourceKey":"target-key"}, "capabilities":{"canEdit":true,"canModifyContent":false}});
        let (mut google, task) = server(vec![(200,serde_json::json!({"files":[source.clone()],"incompleteSearch":false}).to_string()),
            (200,serde_json::json!({"changes":[{"fileId":"held","file":source}],"newStartPageToken":"next"}).to_string())]).await;
        google.endpoint = Some(google.drive_v2_url.to_string());
        let listed = google.list(&credentials(), "root", None).await.unwrap().entries.remove(0);
        assert!(listed.is_shortcut());
        assert!(listed.access.as_ref().unwrap().can_edit);
        assert_eq!(listed.shortcut.as_ref().unwrap().target_resource_key.as_deref(), Some("target-key"));
        let changed = google.changes(&credentials(), "cursor").await.unwrap().changes.remove(0).entry.unwrap();
        assert_eq!(changed.shortcut, listed.shortcut);
        for request in task.await.unwrap() {
            let target = request.split_whitespace().nth(1).unwrap();
            let url = Url::parse(&format!("http://controlled{target}")).unwrap();
            let fields = url.query_pairs().find(|(key,_)| key == "fields").unwrap().1.into_owned();
            assert!(fields.contains("shortcutDetails(targetId,targetMimeType,targetResourceKey)"));
        }
    }

    #[tokio::test]
    async fn shortcut_resolution_uses_current_target_metadata_and_never_downloads_shortcut_bytes() {
        for (status, body, accessible) in [
            (200, serde_json::json!({"id":"target-id","name":"next","mimeType":"application/vnd.google-apps.shortcut","parents":[],"trashed":false,
                "shortcutDetails":{"targetId":"terminal-id","targetMimeType":"text/plain"}}).to_string(), true),
            (200, serde_json::json!({"id":"target-id","name":"gone","mimeType":"text/plain","parents":[],"trashed":true}).to_string(), false),
            (403, "{}".into(), false), (404, "{}".into(), false),
        ] {
            let (mut google, task) = server(vec![(200, shortcut_file("same", "target-id")), (status, body)]).await;
            let source = google.name_metadata(&credentials(), "held").await.unwrap().entry;
            google.endpoint = Some(google.drive_v2_url.to_string());
            let result = google.shortcut_target(&credentials(), &source).await;
            match status {
                200 if accessible => {
                    let entry = result.unwrap();
                    assert!(entry.is_shortcut());
                    assert_eq!(entry.shortcut.unwrap().target_id, "terminal-id");
                }
                200 => assert!(matches!(result, Err(ProviderError::NotFound))),
                403 => assert!(matches!(result, Err(ProviderError::PermissionDenied(_)))),
                404 => assert!(matches!(result, Err(ProviderError::NotFound))),
                _ => unreachable!(),
            }
            let directory = tempfile::tempdir().unwrap();
            let destination = directory.path().join("shortcut-bytes");
            assert!(matches!(google.download(&credentials(), &source, &destination).await, Err(ProviderError::Configuration(_))));
            assert!(!destination.exists());
            let requests = task.await.unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[1].starts_with("GET /drive/v2/files/target-id?"));
            assert!(requests[1].to_ascii_lowercase().contains("x-goog-drive-resource-keys: target-id/target-key\r\n"));
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    fn query(request: &str) -> std::collections::HashMap<String, String> {
        let target = request.lines().next().unwrap().split_whitespace().nth(1).unwrap();
        Url::parse(&format!("http://controlled{target}")).unwrap().query_pairs().into_owned().collect()
    }

    #[tokio::test]
    async fn shared_drive_membership_is_paginated_and_preserves_identity() {
        let (google, task) = server(vec![
            (200, json!({"drives":[{"id":"team-a", "name":"Engineering / 客户"}], "nextPageToken":"members-next"})),
            (200, json!({"drives":[{"id":"team-b", "name":"Engineering / 客户"}]})),
        ]).await;
        let first = google.shared_drives(&credentials(), None).await.unwrap();
        assert_eq!(first.drives[0].id, "team-a");
        assert_eq!(first.drives[0].name, "Engineering / 客户");
        assert!(first.drives[0].available);
        assert!(first.drives[0].last_success.is_none() && first.drives[0].error.is_none());
        let second = google.shared_drives(&credentials(), first.next_page.as_deref()).await.unwrap();
        assert_eq!(second.drives[0].id, "team-b");
        assert!(second.next_page.is_none());
        let requests = task.await.unwrap();
        for request in &requests {
            assert_request(request, "drives", &["drives(id,name)", "nextPageToken"]);
            assert_eq!(query(request)["pageSize"], "100");
        }
        assert_eq!(query(&requests[1])["pageToken"], "members-next");
    }

    #[tokio::test]
    async fn shared_drive_membership_rejects_invalid_ids_duplicates_and_pagination() {
        for body in [
            json!({"drives":[{"id":"bad/id", "name":"Invalid"}]}),
            json!({"drives":[{"id":"team", "name":"One"}, {"id":"team", "name":"Two"}]}),
            json!({"nextPageToken":""}), json!({"nextPageToken":"again"}),
            json!({"nextPageToken":"bad\npage"}),
        ] {
            let (google, task) = server(vec![(200, body)]).await;
            assert!(matches!(google.shared_drives(&credentials(), Some("again")).await, Err(ProviderError::InvalidResponse)));
            task.await.unwrap();
        }
        for status in [401, 403, 404, 503] {
            let (google, task) = server(vec![(status, json!({}))]).await;
            assert!(matches!((status, google.shared_drives(&credentials(), None).await),
                (401, Err(ProviderError::Unauthorized)) | (403, Err(ProviderError::PermissionDenied(_)))
                | (404, Err(ProviderError::NotFound)) | (503, Err(ProviderError::Unavailable))));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn shared_drive_listing_scopes_every_page_without_changing_my_drive() {
        let mut shared_file = file("held", false);
        shared_file["parents"] = json!(["team-a"]);
        let (google, task) = server(vec![
            (200, json!({"files":[shared_file], "nextPageToken":"files-next", "incompleteSearch":false})),
            (200, json!({"files":[], "incompleteSearch":false})),
            (200, json!({"files":[], "incompleteSearch":false})),
        ]).await;
        let first = google.list_in_drive(&credentials(), "team-a", None, Some("team-a")).await.unwrap();
        assert_eq!(first.entries[0].parents, vec!["team-a"]);
        assert_eq!(first.entries[0].content_revision.as_deref(), Some(SHA256));
        google.list_in_drive(&credentials(), "team-a", first.next_page.as_deref(), Some("team-a")).await.unwrap();
        google.list(&credentials(), "root", None).await.unwrap();
        let requests = task.await.unwrap();
        for request in &requests[..2] {
            let params = query(request);
            assert_eq!(params["corpora"], "drive");
            assert_eq!(params["driveId"], "team-a");
            assert_eq!(params["supportsAllDrives"], "true");
            assert_eq!(params["includeItemsFromAllDrives"], "true");
            assert_eq!(params["q"], "'team-a' in parents and trashed = false");
        }
        assert_eq!(query(&requests[1])["pageToken"], "files-next");
        let my_drive = query(&requests[2]);
        assert_eq!(my_drive["corpora"], "user");
        assert!(!my_drive.contains_key("driveId"));
    }

    #[tokio::test]
    async fn shared_drive_cursors_keep_scope_and_resolve_removed_state_safely() {
        let (google, task) = server(vec![
            (200, json!({"startPageToken":"team-start"})),
            (200, json!({"changes":[{"fileId":"held", "removed":true}], "nextPageToken":"team-next"})),
            (403, json!({})),
            (200, json!({"changes":[], "newStartPageToken":"team-done"})),
        ]).await;
        let start = google.start_drive_changes(&credentials(), Some("team-a")).await.unwrap();
        let first = google.drive_changes(&credentials(), &start, Some("team-a")).await.unwrap();
        assert!(first.changes[0].removed && first.changes[0].entry.is_none());
        let last = google.drive_changes(&credentials(), first.next_page.as_deref().unwrap(), Some("team-a")).await.unwrap();
        assert_eq!(last.new_start.as_deref(), Some("team-done"));
        let requests = task.await.unwrap();
        for index in [0, 1, 3] {
            let params = query(&requests[index]);
            assert_eq!(params["driveId"], "team-a");
            assert_eq!(params["supportsAllDrives"], "true");
            if index != 0 {
                assert_eq!(params["includeItemsFromAllDrives"], "true");
                assert_eq!(params["restrictToMyDrive"], "false");
                assert_eq!(params["includeRemoved"], "true");
            }
        }
        assert_eq!(query(&requests[3])["pageToken"], "team-next");
        assert_request(&requests[2], "files/held", &["trashed"]);
        assert_eq!(query(&requests[2])["supportsAllDrives"], "true");
    }

    #[tokio::test]
    async fn mixed_drive_and_file_events_advance_only_the_scoped_cursor() {
        let (google, task) = server(vec![
            (200, json!({"changes":[
                {"changeType":"drive", "driveId":"team-a"},
                {"changeType":"file", "fileId":"held", "file":file("held", false)},
                {"fileId":"legacy", "file":file("legacy", false)}
            ], "nextPageToken":"team-next"})),
            (200, json!({"changes":[{"changeType":"drive", "driveId":"team-a"}],
                "newStartPageToken":"team-done"})),
        ]).await;
        let first = google.drive_changes(&credentials(), "team-start", Some("team-a")).await.unwrap();
        assert_eq!(first.changes.len(), 2);
        assert_eq!(first.changes[0].id, "held");
        assert_eq!(first.changes[1].id, "legacy");
        assert!(first.changes.iter().all(|change| !change.removed && change.entry.is_some()));
        assert_eq!(first.next_page.as_deref(), Some("team-next"));
        assert!(first.new_start.is_none());
        let last = google.drive_changes(&credentials(), first.next_page.as_deref().unwrap(), Some("team-a")).await.unwrap();
        assert!(last.changes.is_empty() && last.next_page.is_none());
        assert_eq!(last.new_start.as_deref(), Some("team-done"));
        let requests = task.await.unwrap();
        for request in &requests {
            assert_request(request, "changes", &["changeType", "driveId", "fileId"]);
            assert_eq!(query(request)["driveId"], "team-a");
        }
        assert_eq!(query(&requests[0])["pageToken"], "team-start");
        assert_eq!(query(&requests[1])["pageToken"], "team-next");
    }

    #[tokio::test]
    async fn drive_membership_removal_preserves_root_uncertainty_and_cursor() {
        let (google, task) = server(vec![
            (200, json!({"changes":[{"changeType":"drive", "driveId":"team-a", "removed":true}],
                "nextPageToken":"team-next"})),
            (200, json!({"changes":[{"changeType":"drive", "driveId":"team-a", "removed":true}],
                "newStartPageToken":"team-done"})),
        ]).await;
        let first = google.drive_changes(&credentials(), "team-start", Some("team-a")).await.unwrap();
        assert_eq!(first.next_page.as_deref(), Some("team-next"));
        assert!(first.new_start.is_none());
        let last = google.drive_changes(&credentials(), first.next_page.as_deref().unwrap(), Some("team-a")).await.unwrap();
        assert!(last.next_page.is_none());
        assert_eq!(last.new_start.as_deref(), Some("team-done"));
        for page in [first, last] {
            assert_eq!(page.changes.len(), 1);
            assert_eq!(page.changes[0].id, "team-a");
            assert!(page.changes[0].removed);
            assert!(page.changes[0].entry.is_none());
        }
        let requests = task.await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert_request(request, "changes", &["changeType", "driveId"]);
            assert_eq!(query(request)["driveId"], "team-a");
        }
        assert_eq!(query(&requests[1])["pageToken"], "team-next");
    }

    #[tokio::test]
    async fn drive_events_require_matching_scope_and_file_events_keep_validation() {
        for (scope, change) in [
            (Some("team-a"), json!({"changeType":"drive", "driveId":"team-b", "removed":true})),
            (Some("team-a"), json!({"changeType":"drive", "driveId":"bad/id"})),
            (Some("team-a"), json!({"changeType":"drive", "removed":true})),
            (Some("team-a"), json!({"changeType":"drive", "driveId":"team-a", "fileId":"held"})),
            (Some("team-a"), json!({"changeType":"unknown", "fileId":"held", "file":file("held", false)})),
            (Some("team-a"), json!({"changeType":"file", "driveId":"team-a", "removed":true})),
            (Some("team-a"), json!({"changeType":"file", "fileId":"bad/id", "removed":true})),
            (Some("team-a"), json!({"changeType":"file", "fileId":"held", "file":file("other", false)})),
            (Some("team-a"), json!({"changeType":"file", "fileId":"held"})),
        ] {
            let (google, task) = server(vec![(200, changes(change))]).await;
            assert!(matches!(google.drive_changes(&credentials(), "cursor", scope).await,
                Err(ProviderError::InvalidResponse)));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn user_change_log_accepts_shared_drive_events_without_losing_file_changes() {
        let (google, task) = server(vec![(200, json!({"changes":[
            {"changeType":"drive", "driveId":"team-a"},
            {"changeType":"drive", "driveId":"team-b", "removed":true},
            {"changeType":"file", "fileId":"held", "file":file("held", false)}
        ], "newStartPageToken":"user-next"}))]).await;
        let page = google.drive_changes(&credentials(), "user-start", None).await.unwrap();
        assert_eq!(page.new_start.as_deref(), Some("user-next"));
        assert_eq!(page.changes.len(), 2);
        assert_eq!(page.changes[0].id, "team-b");
        assert!(page.changes[0].removed && page.changes[0].entry.is_none());
        assert_eq!(page.changes[1].id, "held");
        assert!(page.changes[1].entry.is_some());
        let requests = task.await.unwrap();
        assert_eq!(query(&requests[0])["restrictToMyDrive"], "false");
        assert_eq!(query(&requests[0])["includeItemsFromAllDrives"], "true");
    }

    #[tokio::test]
    async fn invalid_shared_drive_scope_and_tokens_never_send_requests() {
        let (google, task) = server(vec![]).await;
        task.await.unwrap();
        assert!(matches!(google.shared_drives(&credentials(), Some("bad\npage")).await, Err(ProviderError::InvalidResponse)));
        assert!(matches!(google.list_in_drive(&credentials(), "root", None, Some("bad/id")).await, Err(ProviderError::InvalidResponse)));
        assert!(matches!(google.start_drive_changes(&credentials(), Some("bad/id")).await, Err(ProviderError::InvalidResponse)));
        assert!(matches!(google.drive_changes(&credentials(), "cursor", Some("bad/id")).await, Err(ProviderError::InvalidResponse)));
        let empty = Credentials { access_token: String::new(), refresh_token: String::new() };
        assert!(matches!(google.shared_drives(&empty, None).await, Err(ProviderError::Unauthorized)));
    }

    #[tokio::test]
    async fn shared_drive_download_denial_prevents_media_request() {
        let mut metadata = file("held", false);
        metadata["capabilities"] = json!({"canDownload":false});
        let entry = serde_json::from_value::<DriveFile>(metadata.clone()).unwrap().into_entry();
        let (google, task) = server(vec![(200, metadata)]).await;
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("held");
        assert!(google.download(&credentials(), &entry, &destination).await.unwrap_err().to_string().contains("does not permit downloading"));
        assert!(!destination.exists());
        let requests = task.await.unwrap();
        assert_request(&requests[0], "files/held", &["canDownload"]);
        assert_eq!(query(&requests[0])["supportsAllDrives"], "true");
    }

    use super::*;
    use serde_json::{Value, json};

    const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

    fn credentials() -> Credentials {
        Credentials { access_token: "discovery-account".into(), refresh_token: String::new() }
    }

    #[tokio::test]
    async fn start_cursor_uses_account_credentials_and_isolated_drive_endpoint() {
        let (google, task) = server(vec![(200, json!({"startPageToken":"start-cursor"}))]).await;
        assert_eq!(google.start_changes(&credentials()).await.unwrap(), "start-cursor");
        assert_request(&task.await.unwrap()[0], "changes/startPageToken", &["startPageToken"]);
    }

    #[tokio::test]
    async fn empty_credentials_and_invalid_scope_are_rejected_without_requests() {
        let (google, task) = server(vec![]).await;
        task.await.unwrap();
        let empty = Credentials { access_token: String::new(), refresh_token: String::new() };
        assert!(matches!(google.verify_scope(&empty, "root").await, Err(ProviderError::Unauthorized)));
        assert!(matches!(google.verify_scope(&credentials(), "bad/id").await, Err(ProviderError::InvalidResponse)));
    }

    fn file(id: &str, trashed: bool) -> Value {
        json!({"id": id, "name": "current.txt", "mimeType": "text/plain", "parents": ["root"],
            "size": "3", "version": "7", "trashed": trashed, "sha256Checksum": SHA256, "md5Checksum": MD5})
    }

    fn changes(change: Value) -> Value {
        json!({"changes": [change], "newStartPageToken": "next-cursor"})
    }

    async fn server(replies: Vec<(u16, Value)>) -> (Google, tokio::task::JoinHandle<Vec<String>>) {
        let (mut google, server) = super::name_metadata_tests::server(
            replies.into_iter().map(|(status, body)| (status, body.to_string())).collect()).await;
        google.client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
        google.endpoint = Some(google.drive_v2_url.replace("/drive/v2", "/drive/v3"));
        (google, server)
    }

    fn assert_request(request: &str, path: &str, fields: &[&str]) {
        assert!(request.starts_with(&format!("GET /drive/v3/{path}?")));
        assert!(request.to_ascii_lowercase().contains("authorization: bearer discovery-account\r\n"));
        let target = request.lines().next().unwrap().split_whitespace().nth(1).unwrap();
        let url = Url::parse(&format!("http://controlled{target}")).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        let mask = query.get("fields").unwrap();
        for field in fields { assert!(mask.contains(field), "missing {field} in {mask}"); }
    }

    #[tokio::test]
    async fn scope_requires_exact_accessible_untrashed_folder() {
        let (google, task) = server(vec![(200, json!({"id":"root", "mimeType":"application/vnd.google-apps.folder", "trashed":false}))]).await;
        google.verify_scope(&credentials(), "root").await.unwrap();
        let requests = task.await.unwrap();
        assert_request(&requests[0], "files/root", &["id", "mimeType", "trashed"]);
        assert!(requests[0].contains("supportsAllDrives=true"));
        for body in [
            json!({"id":"other", "mimeType":"application/vnd.google-apps.folder", "trashed":false}),
            json!({"id":"root", "mimeType":"text/plain", "trashed":false}),
            json!({"id":"root", "mimeType":"application/vnd.google-apps.folder"}),
        ] {
            let (google, task) = server(vec![(200, body)]).await;
            assert!(matches!(google.verify_scope(&credentials(), "root").await, Err(ProviderError::InvalidResponse)));
            task.await.unwrap();
        }
        let (google, task) = server(vec![(200, json!({"id":"root", "mimeType":"application/vnd.google-apps.folder", "trashed":true}))]).await;
        assert!(matches!(google.verify_scope(&credentials(), "root").await, Err(ProviderError::NotFound)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn scope_preserves_access_and_offline_failures() {
        for status in [404, 403, 401, 503] {
            let (google, task) = server(vec![(status, json!({}))]).await;
            let error = google.verify_scope(&credentials(), "root").await.unwrap_err();
            assert!(matches!((status, error), (404, ProviderError::NotFound)
                | (403, ProviderError::PermissionDenied(_)) | (401, ProviderError::Unauthorized)
                | (503, ProviderError::Unavailable)));
            task.await.unwrap();
        }
        let (mut google, task) = server(vec![]).await;
        task.await.unwrap();
        assert!(matches!(google.verify_scope(&credentials(), "root").await, Err(ProviderError::Unavailable)));
        google.endpoint = None;
        assert_eq!(google.drive_url(), "https://www.googleapis.com/drive/v3");
    }

    #[tokio::test]
    async fn removed_event_uses_current_restored_state_instead_of_replaying_delete() {
        let mut current = file("held", false);
        current["parents"] = json!(["new-parent"]);
        let (google, task) = server(vec![
            (200, changes(json!({"fileId":"held", "removed":true, "file":file("held", true)}))), (200, current),
        ]).await;
        let page = google.changes(&credentials(), "cursor").await.unwrap();
        assert!(!page.changes[0].removed);
        let entry = page.changes[0].entry.as_ref().unwrap();
        assert_eq!(entry.parents, vec!["new-parent"]);
        assert_eq!(entry.content_revision.as_deref(), Some(SHA256));
        assert_eq!(page.new_start.as_deref(), Some("next-cursor"));
        let requests = task.await.unwrap();
        assert_request(&requests[0], "changes", &["sha256Checksum", "md5Checksum", "trashed"]);
        assert_request(&requests[1], "files/held", &["sha256Checksum", "md5Checksum", "trashed"]);
    }

    #[tokio::test]
    async fn removed_and_trashed_events_require_current_positive_trash_metadata() {
        for change in [json!({"fileId":"held", "removed":true}), json!({"fileId":"held", "file":file("held", true)})] {
            let (google, task) = server(vec![(200, changes(change)), (200, file("held", true))]).await;
            let page = google.changes(&credentials(), "cursor").await.unwrap();
            assert!(page.changes[0].removed);
            let entry = page.changes[0].entry.as_ref().unwrap();
            assert_eq!(entry.id, "held");
            assert_eq!(entry.content_revision.as_deref(), Some(SHA256));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn not_found_and_permission_loss_stay_ambiguous_despite_old_trash_metadata() {
        for status in [404, 403] {
            let (google, task) = server(vec![
                (200, changes(json!({"fileId":"held", "removed":true, "file":file("held", true)}))), (status, json!({})),
            ]).await;
            let page = google.changes(&credentials(), "cursor").await.unwrap();
            assert!(page.changes[0].removed);
            assert!(page.changes[0].entry.is_none());
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn invalid_or_unavailable_current_state_cannot_confirm_deletion() {
        for (status, body) in [
            (200, file("wrong-id", true)), (200, json!({"id":"held", "trashed":true})),
            (401, json!({})), (503, json!({})),
        ] {
            let (google, task) = server(vec![(200, changes(json!({"fileId":"held", "removed":true}))), (status, body)]).await;
            assert!(matches!(google.changes(&credentials(), "cursor").await,
                Err(ProviderError::InvalidResponse | ProviderError::Unauthorized | ProviderError::Unavailable)));
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn list_and_changes_preserve_checksums_without_using_metadata_versions() {
        let sha = file("sha", false);
        let mut md5 = file("md5", false);
        md5.as_object_mut().unwrap().remove("sha256Checksum");
        let mut native = file("native", false);
        native["mimeType"] = json!("application/vnd.google-apps.document");
        let (google, task) = server(vec![
            (200, json!({"files":[sha.clone(), md5.clone(), native.clone()], "incompleteSearch":false})),
            (200, json!({"changes":[{"fileId":"sha", "file":sha}, {"fileId":"md5", "file":md5}, {"fileId":"native", "file":native}], "newStartPageToken":"next"})),
        ]).await;
        let listing = google.list(&credentials(), "root", None).await.unwrap();
        let page = google.changes(&credentials(), "cursor").await.unwrap();
        for entries in [listing.entries, page.changes.into_iter().map(|change| change.entry.unwrap()).collect()] {
            assert_eq!(entries[0].content_revision.as_deref(), Some(SHA256));
            assert_eq!(entries[1].content_revision.as_deref(), Some(MD5));
            assert_eq!(entries[2].content_revision, None);
            assert!(entries.iter().all(|entry| entry.version.as_deref() == Some("7")));
        }
        for request in task.await.unwrap() { assert!(request.contains("sha256Checksum") && request.contains("md5Checksum")); }
    }

    #[tokio::test]
    async fn native_validation_preserves_browser_links_without_content_revision() {
        let mut native = file("native", false);
        native["mimeType"] = json!("application/vnd.google-apps.document");
        let (google, task) = server(vec![(200, native)]).await;
        let entry = google.native_document(&credentials(), "native").await.unwrap();
        assert!(entry.native_kind().is_some());
        assert_eq!(entry.content_revision, None);
        assert_request(&task.await.unwrap()[0], "files/native", &["sha256Checksum", "md5Checksum"]);
    }

    #[tokio::test]
    async fn name_and_remote_inspection_preserve_sha256_and_md5_fallback() {
        for (sha, expected) in [(Some(SHA256), SHA256), (None, MD5)] {
            let body = json!({"id":"held", "title":"current.txt", "mimeType":"text/plain",
                "parents":[{"id":"root"}], "fileSize":"3", "version":"7", "etag":"\"strong\"",
                "labels":{"trashed":false}, "sha256Checksum":sha, "md5Checksum":MD5,
                "capabilities":{"canRename":true, "canDownload":true, "canEdit":true, "canModifyContent":true}});
            let (google, task) = server(vec![(200, body.clone()), (200, body)]).await;
            assert_eq!(google.name_metadata(&credentials(), "held").await.unwrap().entry.content_revision.as_deref(), Some(expected));
            assert_eq!(google.inspect(&credentials(), "held").await.unwrap().entry.content_revision.as_deref(), Some(expected));
            for request in task.await.unwrap() { assert!(request.contains("sha256Checksum") && request.contains("md5Checksum")); }
        }
    }

    #[tokio::test]
    async fn incomplete_current_trash_metadata_never_confirms_deletion() {
        let mut incomplete = file("held", true);
        incomplete.as_object_mut().unwrap().remove("trashed");
        let (google, task) = server(vec![(200, changes(json!({"fileId":"held", "removed":true}))), (200, incomplete)]).await;
        assert!(matches!(google.changes(&credentials(), "cursor").await, Err(ProviderError::InvalidResponse)));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn name_and_remote_native_metadata_never_gain_blob_content_revisions() {
        let body = json!({"id":"held", "title":"Document", "mimeType":"application/vnd.google-apps.document",
            "parents":[{"id":"root"}], "version":"7", "etag":"\"strong\"",
            "labels":{"trashed":false}, "sha256Checksum":SHA256, "md5Checksum":MD5,
            "capabilities":{"canRename":true, "canDownload":false, "canEdit":true, "canModifyContent":false}});
        let (google, task) = server(vec![(200, body.clone()), (200, body)]).await;
        assert_eq!(google.name_metadata(&credentials(), "held").await.unwrap().entry.content_revision, None);
        assert_eq!(google.inspect(&credentials(), "held").await.unwrap().entry.content_revision, None);
        task.await.unwrap();
    }
}

#[cfg(test)]
mod shared_folder_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn shared_listing_preserves_real_parents_owners_permissions_and_pagination() {
        let folder = json!({"id":"shared-root", "name":"Team", "mimeType":"application/vnd.google-apps.folder",
            "parents":["inaccessible-owner-parent"], "trashed":false,
            "sharedWithMeTime":"2026-11-30T10:00:00Z",
            "owners":[{"displayName":"Owner", "emailAddress":"owner@example.com"}],
            "capabilities":{"canEdit":true,"canAddChildren":true}});
        let parentless = json!({"id":"parentless", "name":"Other", "mimeType":"application/vnd.google-apps.folder", "trashed":false});
        let (mut google, task) = super::name_metadata_tests::server(vec![
            (200, json!({"files":[folder],"nextPageToken":"shared-next","incompleteSearch":false}).to_string()),
            (200, json!({"files":[parentless],"incompleteSearch":true}).to_string()),
        ]).await;
        google.endpoint = Some(google.drive_v2_url.replace("/drive/v2", "/drive/v3"));
        google.client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
        let credentials = Credentials { access_token:"shared-account".into(), refresh_token:String::new() };
        let first = google.list_shared(&credentials, None).await.unwrap();
        assert_eq!(first.next_page.as_deref(), Some("shared-next"));
        let entry = &first.entries[0];
        assert!(entry.is_shared_root());
        assert_eq!(entry.parents, ["inaccessible-owner-parent"]);
        assert_eq!(entry.access.as_ref().unwrap(), &EntryAccess { shared_with_me:true,
            owners:vec!["Owner <owner@example.com>".into()], can_edit:false, can_add_children:true });
        let second = google.list_shared(&credentials, first.next_page.as_deref()).await.unwrap();
        assert!(second.incomplete);
        assert!(second.entries[0].parents.is_empty());
        assert_eq!(second.entries[0].access.as_ref().unwrap(), &EntryAccess {
            shared_with_me:true, owners:vec![], can_edit:false, can_add_children:false });
        let requests = task.await.unwrap();
        for (index, request) in requests.iter().enumerate() {
            assert!(request.starts_with("GET /drive/v3/files?"));
            assert!(request.to_ascii_lowercase().contains("authorization: bearer shared-account\r\n"));
            let target = request.lines().next().unwrap().split_whitespace().nth(1).unwrap();
            let url = Url::parse(&format!("http://controlled{target}")).unwrap();
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(query["q"], "sharedWithMe = true and mimeType = 'application/vnd.google-apps.folder' and trashed = false");
            assert_eq!(query.get("pageToken").map(String::as_str), (index == 1).then_some("shared-next"));
            for field in ["sharedWithMeTime", "owners(displayName,emailAddress)", "canModifyContent", "canAddChildren"] {
                assert!(query["fields"].contains(field));
            }
        }
    }

    #[tokio::test]
    async fn ordinary_listing_and_changes_keep_shared_access_and_require_both_write_capabilities() {
        for (can_edit, can_modify_content, expected) in [(true,true,true),(true,false,false),(false,true,false)] {
            let file = json!({"id":"child", "name":"notes.txt", "mimeType":"text/plain", "parents":["shared-root"],
                "trashed":false,"sharedWithMeTime":"2026-11-30T10:00:00Z",
                "owners":[{"emailAddress":"owner@example.com"}],
                "capabilities":{"canEdit":can_edit,"canModifyContent":can_modify_content}});
            let (mut google, task) = super::name_metadata_tests::server(vec![
                (200, json!({"files":[file.clone()],"incompleteSearch":false}).to_string()),
                (200, json!({"changes":[{"fileId":"child","file":file}],"newStartPageToken":"end"}).to_string()),
            ]).await;
            google.endpoint = Some(google.drive_v2_url.replace("/drive/v2", "/drive/v3"));
            google.client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
            let credentials = Credentials { access_token:"shared-account".into(), refresh_token:String::new() };
            let listed = google.list(&credentials,"shared-root",None).await.unwrap().entries.remove(0);
            let changed = google.changes(&credentials,"cursor").await.unwrap().changes.remove(0).entry.unwrap();
            assert_eq!(listed, changed);
            let access = listed.access.unwrap();
            assert!(access.shared_with_me);
            assert_eq!(access.owners, ["owner@example.com"]);
            assert_eq!(access.can_edit, expected);
            assert!(!access.can_add_children);
            let requests = task.await.unwrap();
            assert!(requests[1].contains("restrictToMyDrive=false"));
            assert!(requests[1].contains("includeItemsFromAllDrives=true"));
            assert!(requests[1].contains("supportsAllDrives=true"));
        }
    }
}
