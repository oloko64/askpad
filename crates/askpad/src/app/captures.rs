//! Values from responses that go into variables.

use std::path::Path;

use askpad_core::{
    capture, http,
    locate::Location,
    model::{Capture, CaptureSource, Request},
    variables::Source,
};

use super::App;
use crate::{
    modals::Modal,
    tab::{ResponseState, Tab},
};

impl App {
    /// Puts parts of a response into variables, as the request asks for.
    pub(super) fn capture(
        &mut self,
        index: usize,
        rules: &[Capture],
        response: &http::Response,
    ) -> Vec<(String, Result<Source, String>)> {
        let tab = &mut self.tabs[index];
        // A failed login must not replace a good token.
        if rules.is_empty() || !response.is_success() {
            return Vec::new();
        }
        let root = tab.root().map(Path::to_owned);
        let environment = tab.sent_with.clone();
        let mut captured = Vec::new();
        let mut results = Vec::new();
        for (name, value) in capture::run(rules, response) {
            let own = tab
                .request
                .variables
                .iter_mut()
                .find(|variable| variable.enabled && variable.name.trim() == name);
            let result = value.and_then(|value| {
                if let Some(own) = own {
                    captured.push((name.clone(), value.clone()));
                    own.value = value;
                    return Ok(Source::Request);
                }
                let entry = root
                    .as_ref()
                    .and_then(|root| self.workspace.entry_mut(root))
                    .ok_or("Save the request in a collection first")?;
                let store = entry.store.as_ref().map_err(ToString::to_string)?;
                let environment = environment.as_deref();
                Ok(entry.state.capture(store, environment, &name, value))
            });
            results.push((name, result));
        }
        self.tabs[index].captured.extend(captured);
        if let Some(root) = root {
            self.save_state(&root);
        }
        results
    }

    pub(super) fn ask_for_variable(&mut self, location: &Location) {
        let tab = self.tab();
        let rules = tab.request.captures.iter();
        self.modal = Some(Modal::UseAsVariable {
            tab: tab.id,
            path: location.to_string(),
            name: location.name().unwrap_or_default().to_owned(),
            rules: rules
                .map(|rule| {
                    let (CaptureSource::Body(source) | CaptureSource::Header(source)) =
                        &rule.source;
                    (rule.variable.trim().to_owned(), source.clone())
                })
                .collect(),
        });
    }

    /// Adds a rule to the request, and uses it for the response on the screen.
    pub(super) fn use_as_variable(&mut self, tab: u64, path: String, name: &str) {
        let Some(index) = self.tabs.iter().position(|t| t.id == tab) else {
            return;
        };
        let tab = &mut self.tabs[index];
        let rule = Capture {
            variable: name.trim().to_owned(),
            source: CaptureSource::Body(path),
            enabled: true,
        };
        let is_current = is_sent(tab);
        let rules = &mut tab.request.captures;
        match rules
            .iter_mut()
            .find(|r| r.variable.trim() == rule.variable)
        {
            Some(known) => *known = rule.clone(),
            None => rules.push(rule.clone()),
        }
        let mut results = Vec::new();
        let state = std::mem::replace(&mut tab.response, ResponseState::Empty);
        if let ResponseState::Done(shown) = &state
            && is_current
        {
            results = self.capture(index, &[rule], &shown.response);
        }
        self.tabs[index].response = state;
        if results.is_empty() {
            self.toasts
                .info("The rule is added. The next successful response fills the variable");
        } else if let ResponseState::Done(shown) = &mut self.tabs[index].response {
            shown.update_captured(results);
        }
    }
}

/// Whether the response belongs to the request as it is now. A response from the
/// history or from before a change must not fill a variable.
fn is_sent(tab: &Tab) -> bool {
    let essential = |request: &Request| Request {
        name: String::new(),
        captures: Vec::new(),
        // A response can have changed their values.
        variables: Vec::new(),
        ..request.clone()
    };
    let sent = tab.sent.as_ref();
    sent.is_some_and(|sent| essential(sent) == essential(&tab.request))
}
