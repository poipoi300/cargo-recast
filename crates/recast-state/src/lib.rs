//! Optional, dependency-free app state for live Rust applications.
//!
//! A [Selection] keeps its place across menu edits. [Fields] stores values
//! by stable key and clones them on first write. [Session] lets a preview ask
//! for exactly the data the host chooses to export.
#![forbid(unsafe_code)]

mod fields;
mod session;
pub use fields::{Fields, Reset};
pub use session::Session;

/// A slash-separated page key. The empty string denotes the root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Selection(String);

/// Why a page remained selected or changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resolution {
    Kept,
    Fallback,
    Parent,
    Root,
}

impl Selection {
    pub fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    pub fn path(&self) -> &str {
        &self.0
    }

    /// Prefer the current page, then an explicit fallback if it exists,
    /// then the closest surviving parent, finally the root.
    ///
    /// ```
    /// use recast_state::{Resolution,Selection};
    /// let mut page=Selection::new("settings/video/advanced");
    /// let result=page.reconcile(&["settings","settings/video"],None);
    /// assert_eq!(result,Resolution::Parent);
    /// assert_eq!(page.path(),"settings/video");
    /// ```
    pub fn reconcile(&mut self, pages: &[&str], fallback: Option<&str>) -> Resolution {
        if self.0.is_empty() || pages.contains(&self.path()) {
            return Resolution::Kept;
        }
        if let Some(target) = fallback
            && (target.is_empty() || pages.contains(&target))
        {
            self.0 = target.into();
            return Resolution::Fallback;
        }
        while let Some(pos) = self.0.rfind('/') {
            self.0.truncate(pos);
            if pages.contains(&self.path()) {
                return Resolution::Parent;
            }
        }
        self.0.clear();
        Resolution::Root
    }
}

#[cfg(test)]
mod tests;
