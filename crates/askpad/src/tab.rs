//! One open request with its response.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use askpad_core::{
    bundle::files_of,
    certificates::Candidates,
    cookies::Jar,
    http::{Engine, SendId},
    json,
    log::State,
    model::{Auth, Body, Collection, KeyValue, Request},
    oauth::{TokenSource, Tokens},
    prepare::{PreparedRequest, prepare},
    resolve::{Resolved, Traced, oauth2, preview, resolve, trace},
    sent::Sent,
    socket::Socket,
    url::split_query,
    variables::{HIDDEN, Problem, Scopes, references, with_dots},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    body_search::BodySearch, folded_body::FoldedBody, request_panel::Section,
    response_panel::Shown, sent_panel::SentView, socket_panel::SocketView,
    stream_panel::StreamView, token_panel::Pending,
};

pub enum ResponseState {
    Empty,
    Loading {
        id: SendId,
        since: Instant,
    },
    Failed(String),
    /// Not sent, because of its variables.
    Blocked(Vec<Problem>),
    Done(Box<Shown>),
    Socket(Box<SocketView>),
    Stream(Box<StreamView>),
}

/// What surrounds a request: its collection and the variables it can use.
#[derive(Default)]
pub struct Context {
    /// With the headers and auth of the folders around the request.
    pub collection: Option<Collection>,
    /// Says where the auth comes from.
    pub inherited_auth: String,
    /// Why nothing can be sent, for example because a folder cannot be read.
    pub problem: Option<String>,
    pub scopes: Arc<Scopes>,
    pub cookies: Option<Arc<Jar>>,
    pub certificates: Candidates,
    pub tokens: Arc<Tokens>,
    /// File name of the selected environment.
    pub environment: Option<String>,
    pub pending_tokens: Vec<Pending>,
    /// Files that must not be sent before the user agreed.
    pub unconfirmed_files: BTreeSet<String>,
}

impl Context {
    /// Whether the address gets a client certificate.
    pub fn needs_certificate(&self, request: &Request) -> bool {
        let resolved = resolve(request, self.collection.as_ref(), &self.scopes);
        prepare(&resolved.request)
            .is_ok_and(|request| self.certificates.choose(&request.url).is_some())
    }

    /// Where the token of a request comes from, if it uses OAuth 2, and the problems with
    /// the variables of its settings.
    pub fn token_source(&self, request: &Request) -> Option<(TokenSource, Vec<Problem>)> {
        let (settings, problems) = oauth2(request, self.collection.as_ref(), &self.scopes)?;
        let environment = self.environment.as_deref();
        let source = TokenSource::new(settings, environment, Arc::clone(&self.tokens));
        Some((source, problems))
    }

    /// The address that is sent, for showing it while it is typed. It has no secrets.
    pub fn preview_url(&self, request: &Request) -> Option<String> {
        if self.problem.is_some() {
            return None;
        }
        let mut auth = match (&request.auth, &self.collection) {
            (Auth::Inherit, Some(collection)) => collection.auth.clone(),
            (auth, _) => auth.clone(),
        };
        if let Auth::ApiKey { value, .. } = &mut auth
            && references(value).is_empty()
            && !value.is_empty()
        {
            HIDDEN.clone_into(value);
        }
        let only_url = Request {
            url: request.url.clone(),
            params: request.params.clone(),
            auth,
            ..Request::default()
        };
        let resolved = preview(&only_url, self.collection.as_ref(), &self.scopes);
        let url = prepare(&resolved.request).ok()?.url;
        Some(with_dots(url.as_str()))
    }
}

/// Where a request is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub root: PathBuf,
    pub path: PathBuf,
}

impl Source {
    pub fn is(&self, root: &Path, path: &Path) -> bool {
        self.root == root && self.path == path
    }
}

/// Which history a sent request belongs to. The tab can be saved, moved or closed before
/// the answer arrives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub collection: Option<Uuid>,
    /// The file of the request. It follows the file, and is `None` once that is gone.
    pub path: Option<PathBuf>,
}

/// Where a request from the history comes from. Its tab has a copy of what was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCopy {
    pub id: Uuid,
    /// Milliseconds since 1970.
    pub time: i64,
    /// The request that it was sent from. It follows the file, and is `None` once that is
    /// gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Source>,
}

/// A tab as it is kept until the next start.
impl fmt::Debug for SavedTab {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedTab")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collection: Option<PathBuf>,
    /// The edited request and the version on disk that it is based on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<Box<(Request, Request)>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    captured: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<HistoryCopy>,
}

impl SavedTab {
    /// `None` if nothing is left of it.
    pub fn restore(self, id: u64, find: impl Fn(&Source) -> Option<Request>) -> Option<Tab> {
        let current = self.source.as_ref().and_then(find);
        match (self.source, self.draft, current) {
            (Some(source), None, Some(current)) => Some(Tab::open(id, source, current)),
            (Some(source), Some(draft), Some(current)) => {
                let (request, saved) = *draft;
                let mut tab = Tab {
                    saved,
                    captured: self.captured,
                    ..Tab::open(id, source, request)
                };
                tab.refresh(&current);
                Some(tab)
            }
            (source, Some(draft), _) => {
                let (request, saved) = *draft;
                let is_copy = self.history.is_some();
                Some(Tab {
                    collection: source.map(|source| source.root).or(self.collection),
                    captured: self.captured,
                    history: self.history,
                    saved: if is_copy { saved } else { Request::default() },
                    ..Tab::new(id, request)
                })
            }
            (_, None, _) => None,
        }
    }
}

pub struct Tab {
    pub id: u64,
    pub source: Option<Source>,
    /// The collection whose variables are used until there is a source.
    pub collection: Option<PathBuf>,
    /// Set until the copy is saved as a request of its own.
    pub history: Option<HistoryCopy>,
    /// The request as it is on disk, with the values of its secrets. For a copy from the
    /// history, it is what was sent.
    pub saved: Request,
    pub request: Request,
    /// Values that responses put into variables of the request. They are never
    /// written to its file, which others can read.
    pub captured: BTreeMap<String, String>,
    pub section: Section,
    /// The WebSocket message that is being edited.
    pub message: usize,
    pub response: ResponseState,
    /// A body that is being written to a file.
    pub download: Option<SendId>,
    /// The environment that was selected when the request was sent.
    pub sent_with: Option<String>,
    /// The request that the response belongs to.
    pub sent: Option<Request>,
    pub origin: Origin,
    /// The same with its values, as it was sent. Only in memory, because it has secrets.
    pub sent_view: Option<Box<SentView>>,
    /// Whether the last request had a token of OAuth 2.
    pub sent_token: bool,
    /// Why the JSON body is not valid. Updated when the body changes.
    pub json_problem: Option<json::Problem>,
    /// The search in the text of the body.
    pub body_search: BodySearch,
    pub folded_body: FoldedBody,
}

impl Tab {
    pub fn new(id: u64, request: Request) -> Self {
        let mut tab = Self {
            id,
            source: None,
            collection: None,
            history: None,
            saved: Request::default(),
            request,
            captured: BTreeMap::new(),
            section: Section::Params,
            message: 0,
            response: ResponseState::Empty,
            download: None,
            sent_with: None,
            sent: None,
            origin: Origin::default(),
            sent_view: None,
            sent_token: false,
            json_problem: None,
            body_search: BodySearch::default(),
            folded_body: FoldedBody::default(),
        };
        tab.check_json();
        tab
    }

    pub fn open(id: u64, source: Source, request: Request) -> Self {
        Self {
            source: Some(source),
            saved: request.clone(),
            ..Self::new(id, request)
        }
    }

    /// The folder of the collection that the request belongs to.
    pub fn root(&self) -> Option<&Path> {
        let source = self.source.as_ref().map(|source| &source.root);
        source.or(self.collection.as_ref()).map(PathBuf::as_path)
    }

    pub fn to_saved(&self) -> SavedTab {
        SavedTab {
            source: self.source.clone(),
            collection: self.collection.clone(),
            draft: (self.request != self.saved || self.history.is_some())
                .then(|| Box::new((self.request.clone(), self.saved.clone()))),
            captured: self.captured.clone(),
            history: self.history.clone(),
        }
    }

    /// Takes over the version that is on disk now, unless there are own changes.
    pub fn refresh(&mut self, current: &Request) {
        if !self.is_changed() && self.saved != *current {
            self.replace(current.clone());
        }
        if self.without_captured() == *current {
            self.saved = current.clone();
        }
    }

    /// Shows what is on disk.
    pub fn replace(&mut self, current: Request) {
        self.request = current.clone();
        self.saved = current;
        self.captured.clear();
        self.check_json();
    }

    /// The request as it is saved. Captured values become what they were before,
    /// unless the user changed them since. The values of secrets are still in it.
    pub fn without_captured(&self) -> Request {
        let mut request = self.request.clone();
        for variable in &mut request.variables {
            if self.captured.get(variable.name.trim()) == Some(&variable.value) {
                let mut saved = self.saved.variables.iter();
                variable.value = saved
                    .find(|saved| saved.name == variable.name)
                    .map_or_else(String::new, |saved| saved.value.clone());
            }
        }
        request
    }

    pub fn is_changed(&self) -> bool {
        if self.captured.is_empty() {
            return self.request != self.saved;
        }
        self.without_captured() != self.saved
    }

    /// A new tab that was not used yet.
    pub fn is_blank(&self) -> bool {
        self.source.is_none() && self.history.is_none() && !self.is_changed()
    }

    /// Sends the request. With `force`, unknown variables are sent as they are written.
    pub fn send(&mut self, engine: &mut Engine, context: &Context, force: bool) {
        self.move_query_to_params();
        self.cancel(engine);
        self.sent = Some(self.request.clone());
        self.sent_view = None;
        let Traced {
            resolved,
            hidden,
            secrets,
        } = trace(&self.request, context.collection.as_ref(), &context.scopes);
        let problems = resolved.problems.clone();
        let prepared = self.prepare_resolved(resolved, &hidden, context, force);
        if let Ok(prepared) = &prepared
            && !self.request.is_websocket()
        {
            let sent = Sent::new(prepared, &hidden, secrets, &problems);
            self.sent_view = Some(Box::new(SentView::new(sent)));
        }
        self.sent_token = prepared.as_ref().is_ok_and(|sent| sent.token.is_some());
        self.response = match prepared {
            Ok(request) if self.request.is_websocket() => {
                let socket = engine.connect(request, context.cookies.as_ref());
                ResponseState::Socket(Box::new(SocketView::new(socket)))
            }
            Ok(request) => ResponseState::Loading {
                id: engine.send(request, context.cookies.as_ref()),
                since: Instant::now(),
            },
            Err(state) => state,
        };
    }

    pub fn prepare(
        &self,
        context: &Context,
        force: bool,
    ) -> Result<PreparedRequest, ResponseState> {
        let traced = trace(&self.request, context.collection.as_ref(), &context.scopes);
        self.prepare_resolved(traced.resolved, &traced.hidden, context, force)
    }

    fn prepare_resolved(
        &self,
        mut resolved: Resolved,
        hidden: &Request,
        context: &Context,
        force: bool,
    ) -> Result<PreparedRequest, ResponseState> {
        if let Some(problem) = &context.problem {
            return Err(ResponseState::Failed(problem.clone()));
        }
        let files = files_of(&self.request).into_iter();
        let unconfirmed = files.filter(|file| context.unconfirmed_files.contains(*file));
        resolved
            .problems
            .extend(unconfirmed.map(|file| Problem::ImportedFile(file.to_owned())));
        if !resolved.problems.is_empty() && !force {
            return Err(ResponseState::Blocked(resolved.problems));
        }
        let mut prepared = prepare(&resolved.request).map_err(ResponseState::Failed)?;
        prepared.certificates = context.certificates.clone();
        prepared.find_secrets(hidden);
        if prepared.token.is_some() {
            if context.scopes.is_locked {
                let problem = "This request needs an access token. Unlock your secrets first";
                return Err(ResponseState::Failed(problem.into()));
            }
            let source = context.token_source(&self.request);
            prepared.token = source.map(|(source, _)| source);
        }
        Ok(prepared)
    }

    pub fn cancel(&mut self, engine: &mut Engine) {
        match &mut self.response {
            ResponseState::Loading { id, .. } => {
                engine.cancel(*id);
                self.response = ResponseState::Empty;
            }
            ResponseState::Socket(view) => view.socket.close(1000, ""),
            ResponseState::Stream(view) => view.stream.stop(),
            _ => {}
        }
    }

    /// Whether a request or a connection is running.
    pub fn is_running(&self) -> bool {
        match &self.response {
            ResponseState::Loading { .. } => true,
            ResponseState::Socket(view) => view.socket.log().is_running(),
            ResponseState::Stream(view) => view.stream.log().is_running(),
            _ => false,
        }
    }

    /// The connection, if messages can be sent now.
    pub fn open_socket(&self) -> Option<&Socket> {
        match &self.response {
            ResponseState::Socket(view) => {
                let is_open = matches!(view.socket.log().state, State::Open { .. });
                is_open.then_some(&view.socket)
            }
            _ => None,
        }
    }

    /// Moves `?a=b` from the URL into the parameter table.
    pub fn move_query_to_params(&mut self) {
        let (base, params) = split_query(&self.request.url);
        if base == self.request.url {
            return;
        }
        self.request.url = base;
        for param in params {
            merge(&mut self.request.params, param);
        }
    }

    pub fn check_json(&mut self) {
        self.json_problem = match &self.request.body {
            Body::Json { text } if !text.trim().is_empty() => json::check_template(text).err(),
            Body::GraphQl { variables, .. } if !variables.trim().is_empty() => {
                json::check_template(variables).err()
            }
            _ => None,
        };
    }
}

/// Pasting the same URL twice must not double its parameters.
fn merge(params: &mut Vec<KeyValue>, param: KeyValue) {
    if params.contains(&param) {
        return;
    }
    let mut same_name = params
        .iter_mut()
        .filter(|p| p.enabled && p.name == param.name);
    match (same_name.next(), same_name.next()) {
        (Some(existing), None) => existing.value = param.value,
        _ => params.push(param),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_query_updates_the_table() {
        let mut tab = Tab::new(0, Request::default());
        tab.request.params = vec![KeyValue::new("page", "1"), KeyValue::new("keep", "x")];
        for _ in 0..2 {
            tab.request.url = "https://a.io/x?page=2&new=a%20b".into();
            tab.move_query_to_params();
        }
        assert_eq!(tab.request.url, "https://a.io/x");
        let rows: Vec<_> = tab
            .request
            .params
            .iter()
            .map(|p| format!("{}={}", p.name, p.value))
            .collect();
        assert_eq!(rows, ["page=2", "keep=x", "new=a b"]);
    }
}
