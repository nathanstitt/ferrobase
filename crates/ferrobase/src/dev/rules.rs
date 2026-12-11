//! The table of spec 10: what goes to a page for one batch. The first rule that matches wins.

/// What a page gets for a batch, as the `action` of the `built` event and the `result` of the `applied` event.
/// The order of the variants is the strength: the `built` event has the strongest action that any page got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// Nothing goes to the page.
    None,
    /// A new stylesheet.
    Css,
    /// New JavaScript (and maybe a new stylesheet).
    Refresh,
    /// The page loads again.
    Reload,
}

/// What is true for one batch.
#[derive(Debug, Clone, Copy, Default)]
#[expect(clippy::struct_excessive_bools, reason = "one flag for each condition of spec 10, which can be true together")]
pub struct Facts {
    /// The web task or the styles step failed (rule 1).
    pub failed: bool,
    /// The batch has a path of the class Config, Routes or Public (rule 2).
    pub reload_class: bool,
    /// The backend started again with another schema version (rule 3).
    pub schema_changed: bool,
    /// Fast Refresh is on and available (rule 5 applies when it is not).
    pub fast_refresh: bool,
    /// The stylesheet changed (rule 6).
    pub css_changed: bool,
}

/// What the engine gave for one page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageUpdate {
    /// A patch of the modules that the page holds.
    Patch,
    /// The engine cannot patch the page.
    FullReload,
    /// No change for the page.
    Noop,
}

/// The message for one page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// An `error` of the kind `build`: the page keeps its code and shows the overlay.
    Error,
    /// A `reload`, with the reason.
    Reload(&'static str),
    /// An `update` with the JavaScript patch, the stylesheet, or both.
    Update {
        /// The update has the JavaScript patch.
        js: bool,
        /// The update has the stylesheet.
        css: bool,
    },
    /// No message.
    Nothing,
}

/// The rules of spec 10, in their order: the first rule that matches gives the message.
#[must_use]
pub fn decide(facts: Facts, page: PageUpdate) -> Decision {
    if facts.failed {
        return Decision::Error;
    }
    if facts.reload_class {
        return Decision::Reload("config, routes or public");
    }
    if facts.schema_changed {
        return Decision::Reload("schema version");
    }
    if page == PageUpdate::FullReload {
        return Decision::Reload("engine");
    }
    if !facts.fast_refresh && page == PageUpdate::Patch {
        return Decision::Reload("no fast refresh");
    }
    if page == PageUpdate::Patch || facts.css_changed {
        return Decision::Update { js: page == PageUpdate::Patch, css: facts.css_changed };
    }
    Decision::Nothing
}

impl Decision {
    /// The action of the message: `refresh` for an update with JavaScript, else `css`. `None` for `Error`: a failed
    /// batch has no action (it gives the `failed` event).
    #[must_use]
    pub fn action(self) -> Option<Action> {
        match self {
            Decision::Error => None,
            Decision::Reload(_) => Some(Action::Reload),
            Decision::Update { js: true, .. } => Some(Action::Refresh),
            Decision::Update { js: false, css: true } => Some(Action::Css),
            Decision::Update { js: false, css: false } | Decision::Nothing => Some(Action::None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of the table of the plan (Task 18), each with the decision it gives.
    #[test]
    fn the_first_rule_that_matches_wins() {
        let rows = [
            ((true, true, true, true, true), PageUpdate::Patch, Decision::Error),
            ((false, true, false, true, true), PageUpdate::Noop, Decision::Reload("config, routes or public")),
            ((false, false, true, true, false), PageUpdate::Noop, Decision::Reload("schema version")),
            ((false, false, false, true, true), PageUpdate::FullReload, Decision::Reload("engine")),
            ((false, false, false, false, false), PageUpdate::Patch, Decision::Reload("no fast refresh")),
            ((false, false, false, false, true), PageUpdate::Noop, Decision::Update { js: false, css: true }),
            ((false, false, false, true, false), PageUpdate::Patch, Decision::Update { js: true, css: false }),
            ((false, false, false, true, true), PageUpdate::Patch, Decision::Update { js: true, css: true }),
            ((false, false, false, false, false), PageUpdate::Noop, Decision::Nothing),
        ];
        for ((failed, reload_class, schema_changed, fast_refresh, css_changed), page, expected) in rows {
            let facts = Facts { failed, reload_class, schema_changed, fast_refresh, css_changed };
            assert_eq!(decide(facts, page), expected, "{facts:?} {page:?}");
        }

        let mut count = 0;
        for bits in 0..32_u8 {
            let facts = Facts {
                failed: bits & 1 != 0,
                reload_class: bits & 2 != 0,
                schema_changed: bits & 4 != 0,
                fast_refresh: bits & 8 != 0,
                css_changed: bits & 16 != 0,
            };
            for page in [PageUpdate::Patch, PageUpdate::FullReload, PageUpdate::Noop] {
                assert_eq!(decide(facts, page), reference(facts, page), "{facts:?} {page:?}");
                count += 1;
            }
        }
        assert_eq!(count, 96);
    }

    /// Spec 10, rule by rule.
    fn reference(facts: Facts, page: PageUpdate) -> Decision {
        if facts.failed {
            return Decision::Error;
        }
        if facts.reload_class {
            return Decision::Reload("config, routes or public");
        }
        if facts.schema_changed {
            return Decision::Reload("schema version");
        }
        if page == PageUpdate::FullReload {
            return Decision::Reload("engine");
        }
        if !facts.fast_refresh && page == PageUpdate::Patch {
            return Decision::Reload("no fast refresh");
        }
        if page == PageUpdate::Patch || facts.css_changed {
            return Decision::Update { js: page == PageUpdate::Patch, css: facts.css_changed };
        }
        Decision::Nothing
    }

    #[test]
    fn the_action_follows_the_decision() {
        assert_eq!(Decision::Update { js: true, css: false }.action(), Some(Action::Refresh));
        assert_eq!(Decision::Update { js: true, css: true }.action(), Some(Action::Refresh));
        assert_eq!(Decision::Update { js: false, css: true }.action(), Some(Action::Css));
        assert_eq!(Decision::Nothing.action(), Some(Action::None));
        assert_eq!(Decision::Reload("engine").action(), Some(Action::Reload));
        assert_eq!(Decision::Error.action(), None);
    }

    #[test]
    fn the_strongest_action_is_the_max() {
        assert_eq!([Action::Css, Action::Reload, Action::Refresh].into_iter().max(), Some(Action::Reload));
        assert_eq!([Action::None, Action::Css].into_iter().max(), Some(Action::Css));
        assert_eq!([Action::Css, Action::Refresh].into_iter().max(), Some(Action::Refresh));
    }
}
