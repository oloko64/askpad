//! What a search found in a text, and which match is the current one.

use std::ops::Range;

use askpad_core::document;
use eframe::egui::{Color32, Ui};

use crate::theme;

const MAX_MATCHES: usize = 10_000;

#[derive(Default)]
pub struct Matches {
    needle: String,
    /// In bytes.
    places: Vec<Range<usize>>,
    index: usize,
    /// Set until the view shows the current match.
    pub reveal: bool,
}

impl Matches {
    pub fn needle(&self) -> &str {
        &self.needle
    }

    pub fn places(&self) -> &[Range<usize>] {
        &self.places
    }

    /// Goes to the first match after a place, or to the first one of the text.
    pub fn find(&mut self, needle: &str, text: &str, from: usize) {
        needle.clone_into(&mut self.needle);
        self.search(text);
        let next = self.places.partition_point(|found| found.start < from);
        self.index = if next < self.places.len() { next } else { 0 };
        self.reveal = !self.places.is_empty();
    }

    /// Searches in a new text. The current match keeps its number.
    pub fn search(&mut self, text: &str) {
        self.places = document::find(text, &self.needle, MAX_MATCHES);
    }

    /// Goes to the first match after a place, or to the last one, without showing it.
    pub fn select(&mut self, place: usize) {
        let next = self.places.partition_point(|found| found.start < place);
        self.index = next.min(self.places.len().saturating_sub(1));
    }

    /// Goes to another match, and from the last one to the first.
    pub fn step(&mut self, forward: bool) {
        let count = self.places.len();
        if count > 0 {
            let step = if forward { 1 } else { count - 1 };
            self.index = (self.index + step) % count;
            self.reveal = true;
        }
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn current(&self) -> Option<Range<usize>> {
        self.places.get(self.index).cloned()
    }

    /// Such as "2 of 7".
    pub fn position(&self) -> String {
        match self.places.len() {
            0 => "Not found".into(),
            MAX_MATCHES => format!("{} of {MAX_MATCHES}+", self.index + 1),
            count => format!("{} of {count}", self.index + 1),
        }
    }

    /// The color of the mark behind a match.
    pub fn color(&self, ui: &Ui, index: usize) -> Color32 {
        let strength = if index == self.index { 0.6 } else { 0.25 };
        theme::warning(ui.visuals().dark_mode).gamma_multiply(strength)
    }
}
