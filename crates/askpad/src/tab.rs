//! One open request with its response.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use askpad_core::{
    http::{Engine, SendId},
    json,
    model::{Body, Collection, KeyValue, Request},
    prepare::{PreparedRequest, prepare},
    resolve::{preview, resolve},
    url::split_query,
    variables::{Problem, Scopes},
};

use crate::{request_panel::Section, response_panel::Shown};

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
}

/// What surrounds a request: its collection and the variables it can use.
#[derive(Default)]
pub struct Context {
    pub collection: Option<Collection>,
    pub scopes: Arc<Scopes>,
}

impl Context {
    /// The address that is sent, for showing it while it is typed.
    pub fn preview_url(&self, request: &Request) -> Option<String> {
        let only_url = Request {
            url: request.url.clone(),
            params: request.params.clone(),
            auth: request.auth.clone(),
            ..Request::default()
        };
        let resolved = preview(&only_url, self.collection.as_ref(), &self.scopes);
        Some(prepare(&resolved.request).ok()?.url.to_string())
    }
}

/// Where a request is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub root: PathBuf,
    pub path: PathBuf,
}

impl Source {
    pub fn is(&self, root: &Path, path: &Path) -> bool {
        self.root == root && self.path == path
    }
}

pub struct Tab {
    pub id: u64,
    pub source: Option<Source>,
    /// The request as it is on disk.
    pub saved: Request,
    pub request: Request,
    pub section: Section,
    pub response: ResponseState,
    /// A body that is being written to a file.
    pub download: Option<SendId>,
    /// Why the JSON body is not valid. Updated when the body changes.
    pub json_problem: Option<String>,
}

impl Tab {
    pub fn new(id: u64, request: Request) -> Self {
        let mut tab = Self {
            id,
            source: None,
            saved: Request::default(),
            request,
            section: Section::Params,
            response: ResponseState::Empty,
            download: None,
            json_problem: None,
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

    pub fn is_changed(&self) -> bool {
        self.request != self.saved
    }

    /// A new tab that was not used yet.
    pub fn is_blank(&self) -> bool {
        self.source.is_none() && !self.is_changed()
    }

    /// Sends the request. With `force`, unknown variables are sent as they are written.
    pub fn send(&mut self, engine: &mut Engine, context: &Context, force: bool) {
        self.move_query_to_params();
        self.cancel(engine);
        self.response = match self.prepare(context, force) {
            Ok(request) => ResponseState::Loading {
                id: engine.send(request),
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
        let resolved = resolve(&self.request, context.collection.as_ref(), &context.scopes);
        if !resolved.problems.is_empty() && !force {
            return Err(ResponseState::Blocked(resolved.problems));
        }
        prepare(&resolved.request).map_err(ResponseState::Failed)
    }

    pub fn cancel(&mut self, engine: &mut Engine) {
        if let ResponseState::Loading { id, .. } = self.response {
            engine.cancel(id);
            self.response = ResponseState::Empty;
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
