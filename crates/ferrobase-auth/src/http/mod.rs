//! The HTTP layer of auth (spec 11): the router of `/api/auth`, the table of its routes, the error answer, the client
//! address and the checks of each request. The binary mounts [`api`] before the static site.
pub mod account_routes;
pub mod address;
pub mod admin_routes;
pub mod app_password_routes;
pub mod error;
pub mod guard;
pub mod impersonate_routes;
pub mod invite_routes;
pub mod mfa_routes;
pub mod oauth_routes;
pub mod open_routes;
pub mod otp_routes;
pub mod session_routes;
pub mod token_routes;

use std::sync::Arc;

use axum::{Router, http::Method, middleware, routing::any};
use ferrobase_sync::{server::Hub, time::Timer};

use crate::{
    AuthError,
    service::Auth,
    settings::AuthSettings,
    throttle::{LimitClass, Throttle},
};

/// Who may call a route (spec 12, the column "Auth").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteAuth {
    /// No caller check.
    None,
    /// The access token of a session (and an API token where [`RouteInfo::api_token`] allows it).
    Bearer,
    /// A bearer, and a proof of the last [`AuthSettings::step_up_minutes`] (step-up, spec 19.3).
    Step,
    /// A pending-step token in the body (spec 19.1).
    Pending,
    /// A bearer of a manager (spec 6).
    Manager,
    /// A bearer of a manager or of a role that holds an operator group (R48; plan G16 PR 2, ruling 13).
    EventReader,
    /// A bearer of a superuser.
    Superuser,
    /// The refresh cookie or a refresh token in the body (R3; R4 also takes a bearer).
    Refresh,
}

/// What an API token may do on a route (spec 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiTokenUse {
    /// An API token is refused (`not_allowed`).
    No,
    /// An API token with the scope `read` passes.
    Read,
    /// An API token with the scope `admin` passes: an admin write whose answer is a receipt only.
    Admin,
    /// An API token with the scopes `read` and `admin` passes: an admin route whose answer carries data (fix H, the
    /// coordinator ruling on R7).
    ReadAdmin,
    /// An API token with any scope passes, and the caller check refuses a session (`not_allowed`): R55 and R56, the
    /// routes of the token itself. App passwords, sessions and impersonation do not use it.
    AnyScope,
}

/// The kinds of session with limits (an impersonation session, spec 21, and a package session) that may call a route
/// (decision D5). A session of the kind `user` and an API token are not limited here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitedKinds {
    /// Neither kind.
    No,
    /// A package session only (R3: an impersonation session has no refresh token).
    Package,
    /// An impersonation session and a package session.
    ImpersonationAndPackage,
}

impl LimitedKinds {
    /// True when a session of `kind` may call the route. Each kind has its own arm, so that a new kind is a decision
    /// here and is not allowed by default.
    #[must_use]
    pub fn allows(self, kind: ferrobase_sync::auth::SessionKind) -> bool {
        use ferrobase_sync::auth::SessionKind;
        match kind {
            SessionKind::User | SessionKind::ApiToken => true,
            SessionKind::Impersonation => self == LimitedKinds::ImpersonationAndPackage,
            SessionKind::Package => matches!(self, LimitedKinds::Package | LimitedKinds::ImpersonationAndPackage),
        }
    }

    /// The column of the route `route` (an id of [`ROUTES`]); `No` for an unknown id.
    #[must_use]
    pub fn of(route: &str) -> LimitedKinds {
        ROUTES.iter().find(|info| info.id == route).map_or(LimitedKinds::No, |info| info.limited)
    }
}

/// One route of spec 12. The tests read [`ROUTES`] to cover each route.
#[derive(Debug, Clone)]
pub struct RouteInfo {
    /// The route's number in spec 12, such as `"R12"`.
    pub id: &'static str,
    /// The method.
    pub method: Method,
    /// The path below `/api/auth`, with `{id}` for a path id.
    pub path: &'static str,
    /// Who may call it.
    pub auth: RouteAuth,
    /// Its class of spec 14.2 besides class G (G for none).
    pub limit: crate::throttle::LimitClass,
    /// Which limited kinds of session may call it (decision D5): an impersonation session R4, R6 and R9; a package
    /// session R3, R4, R6 and R9.
    pub limited: LimitedKinds,
    /// What an API token may do on it.
    pub api_token: ApiTokenUse,
    /// When it needs step-up (spec 19.3): a proof of the last [`AuthSettings::step_up_minutes`].
    pub step_up: StepUp,
}

impl RouteInfo {
    /// True when the route reads a bearer: the kinds `bearer`, `step`, `manager`, `eventReader` and `superuser`, R4 (a bearer, the
    /// cookie or a body token), R25 and R26 (a pending step or a bearer), and R34 and R37 (a bearer for `link` and
    /// `reauth`).
    #[must_use]
    pub fn reads_bearer(&self) -> bool {
        matches!(self.auth, RouteAuth::Bearer | RouteAuth::Step | RouteAuth::Manager | RouteAuth::EventReader | RouteAuth::Superuser)
            || ["R4", "R25", "R26", "R34", "R37"].contains(&self.id)
    }
}

/// The check of an API token with `scopes` on the route `route` (an id of [`ROUTES`]; spec 12.7, 22): `not_allowed`
/// where the route's `api_token` column is `No` (or for an unknown id), `insufficient_scope` when the token lacks a
/// scope that the column names (`read` before `admin`). Each scope passes where the column is `AnyScope`.
///
/// # Errors
///
/// `not_allowed`, `insufficient_scope` (403).
pub(crate) fn api_token_allows(route: &str, scopes: ferrobase_sync::auth::Scopes) -> crate::AuthResult<()> {
    let column = ROUTES.iter().find(|info| info.id == route).map_or(ApiTokenUse::No, |info| info.api_token);
    let missing = match column {
        ApiTokenUse::No => return Err(AuthError::new("not_allowed", 403, "an API token cannot call this route")),
        ApiTokenUse::Read => (!scopes.read).then_some("read"),
        ApiTokenUse::Admin => (!scopes.admin).then_some("admin"),
        ApiTokenUse::ReadAdmin => scopes.lacks(true, false).or((!scopes.admin).then_some("admin")),
        ApiTokenUse::AnyScope => None,
    };
    match missing {
        None => Ok(()),
        Some(scope) => Err(AuthError::new("insufficient_scope", 403, format!("the route needs an API token with the scope {scope}"))),
    }
}

impl ApiTokenUse {
    /// True when the column needs the scope `admin`, which works only while the user is a superuser (spec 22).
    #[must_use]
    pub fn needs_admin(self) -> bool {
        matches!(self, ApiTokenUse::Admin | ApiTokenUse::ReadAdmin)
    }
}

/// True when the column `api_token` of `route` (an id of [`ROUTES`]) is `AnyScope`: the route is for an API token only,
/// and the caller check refuses a session (remote-cli ruling 15). An unknown id is false.
pub(crate) fn api_token_only(route: &str) -> bool {
    ROUTES.iter().any(|info| info.id == route && info.api_token == ApiTokenUse::AnyScope)
}

/// When a route needs step-up (spec 19.3, the list of the `step` routes). The route checks it; the tests read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUp {
    /// Never.
    No,
    /// At each call.
    Always,
    /// At a call with a bearer, not at a call with a pending step (R25, R26).
    WithBearer,
    /// At a call whose body has one of these fields (R43 `superuser` and `demoPackage`; decision D6).
    Fields(&'static [&'static str]),
    /// At a call whose body has the field with this text (R34 `purpose` `link`).
    FieldIs(&'static str, &'static str),
}

/// The routes of spec 12 that the server has. Each route task adds its rows; the test route of `test-routes` is not
/// one of them.
pub static ROUTES: &[RouteInfo] = &[
    RouteInfo {
        id: "R1",
        method: Method::GET,
        path: "/config",
        auth: RouteAuth::None,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R2",
        method: Method::POST,
        path: "/sign-in",
        auth: RouteAuth::None,
        limit: LimitClass::A,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R3",
        method: Method::POST,
        path: "/refresh",
        auth: RouteAuth::Refresh,
        limit: LimitClass::T,
        limited: LimitedKinds::Package,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R4",
        method: Method::POST,
        path: "/sign-out",
        auth: RouteAuth::Refresh,
        limit: LimitClass::G,
        limited: LimitedKinds::ImpersonationAndPackage,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R5",
        method: Method::POST,
        path: "/sign-out-all",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R6",
        method: Method::GET,
        path: "/me",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::ImpersonationAndPackage,
        api_token: ApiTokenUse::Read,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R7",
        method: Method::PATCH,
        path: "/me",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R8",
        method: Method::POST,
        path: "/reauth",
        auth: RouteAuth::Bearer,
        limit: LimitClass::A,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R9",
        method: Method::GET,
        path: "/sessions",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::ImpersonationAndPackage,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R10",
        method: Method::DELETE,
        path: "/sessions/{id}",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R11",
        method: Method::GET,
        path: "/events",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R12",
        method: Method::POST,
        path: "/password/change",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R13",
        method: Method::POST,
        path: "/password/reset/request",
        auth: RouteAuth::None,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R14",
        method: Method::POST,
        path: "/password/reset/confirm",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R15",
        method: Method::POST,
        path: "/email/verify/request",
        auth: RouteAuth::Bearer,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R16",
        method: Method::POST,
        path: "/email/verify/confirm",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R17",
        method: Method::POST,
        path: "/email/change/request",
        auth: RouteAuth::Step,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R18",
        method: Method::POST,
        path: "/email/change/confirm",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R39",
        method: Method::GET,
        path: "/admin/users",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R19",
        method: Method::POST,
        path: "/invite/inspect",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R20",
        method: Method::POST,
        path: "/invite/accept",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R21",
        method: Method::POST,
        path: "/setup",
        auth: RouteAuth::None,
        limit: LimitClass::S,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R22",
        method: Method::POST,
        path: "/otp/request",
        auth: RouteAuth::None,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R23",
        method: Method::POST,
        path: "/otp/verify",
        auth: RouteAuth::None,
        limit: LimitClass::A,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R40",
        method: Method::POST,
        path: "/admin/users",
        auth: RouteAuth::Manager,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        // The answer has an invite token: a credential that becomes a session with every scope.
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R41",
        method: Method::POST,
        path: "/admin/users/{id}/invite",
        auth: RouteAuth::Manager,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        // The answer has an invite token, and `sendTo` mails it to any address: a credential that becomes a session with
        // every scope.
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R42",
        method: Method::DELETE,
        path: "/admin/users/{id}/invite",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::Admin,
        step_up: StepUp::No,
    },
    // R43 with `superuser` also needs a superuser and step-up: the route checks it.
    RouteInfo {
        id: "R43",
        method: Method::PATCH,
        path: "/admin/users/{id}",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        // The answer is the whole user row, also its fields that the patch did not name.
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::Fields(&["superuser", "demoPackage"]),
    },
    // R44 also needs step-up, so an API token never calls it (spec 12.7).
    RouteInfo {
        id: "R44",
        method: Method::DELETE,
        path: "/admin/users/{id}",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    // R45 also needs step-up, so an API token never calls it (spec 12.7).
    RouteInfo {
        id: "R45",
        method: Method::POST,
        path: "/admin/users/{id}/password-reset",
        auth: RouteAuth::Manager,
        limit: LimitClass::M,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    // R46 also needs step-up, so an API token never calls it (spec 12.7, 19.4).
    RouteInfo {
        id: "R46",
        method: Method::POST,
        path: "/admin/users/{id}/mfa-reset",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R47",
        method: Method::POST,
        path: "/admin/users/{id}/sign-out",
        auth: RouteAuth::Manager,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::Admin,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R48",
        method: Method::GET,
        path: "/admin/events",
        auth: RouteAuth::EventReader,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R24",
        method: Method::POST,
        path: "/mfa/verify",
        auth: RouteAuth::Pending,
        limit: LimitClass::P,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    // R25 also takes a bearer with step-up, in place of a pending step.
    RouteInfo {
        id: "R25",
        method: Method::POST,
        path: "/mfa/enrol/start",
        auth: RouteAuth::Pending,
        limit: LimitClass::P,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::WithBearer,
    },
    // R26 also takes a bearer with step-up, in place of a pending step (review 25, item 2).
    RouteInfo {
        id: "R26",
        method: Method::POST,
        path: "/mfa/enrol/confirm",
        auth: RouteAuth::Pending,
        limit: LimitClass::P,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::WithBearer,
    },
    RouteInfo {
        id: "R27",
        method: Method::POST,
        path: "/mfa/disable",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R28",
        method: Method::POST,
        path: "/mfa/recovery-codes",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R49",
        method: Method::GET,
        path: "/admin/settings",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    // R50 also needs step-up, so an API token never calls it (spec 12.7).
    RouteInfo {
        id: "R50",
        method: Method::PATCH,
        path: "/admin/settings",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R29",
        method: Method::GET,
        path: "/tokens",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R30",
        method: Method::POST,
        path: "/tokens",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R31",
        method: Method::DELETE,
        path: "/tokens/{id}",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R32",
        method: Method::POST,
        path: "/tokens/revoke-all",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    // R33 needs step-up, so an API token never calls it (spec 12.7, 21).
    RouteInfo {
        id: "R33",
        method: Method::POST,
        path: "/impersonate",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    // R34 to R37: "none" in the column; R34 and R37 read a bearer for `link` and `reauth` (spec 12.6).
    RouteInfo {
        id: "R34",
        method: Method::POST,
        path: "/oauth/start",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::FieldIs("purpose", "link"),
    },
    RouteInfo {
        id: "R35",
        method: Method::GET,
        path: "/oauth/go",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R36",
        method: Method::GET,
        path: "/oauth/callback",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R37",
        method: Method::POST,
        path: "/oauth/exchange",
        auth: RouteAuth::None,
        limit: LimitClass::T,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R38",
        method: Method::DELETE,
        path: "/identities/{id}",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R51",
        method: Method::GET,
        path: "/admin/providers",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::ReadAdmin,
        step_up: StepUp::No,
    },
    // R52 and R53 need step-up, so an API token never calls them (spec 12.7).
    RouteInfo {
        id: "R52",
        method: Method::PUT,
        path: "/admin/providers/{id}",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    RouteInfo {
        id: "R53",
        method: Method::DELETE,
        path: "/admin/providers/{id}",
        auth: RouteAuth::Superuser,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    // The create of an app password (the spec of the DAV package, section 8.1; plan dav-1a, ruling 12): as R30, a
    // session of a user with step-up.
    RouteInfo {
        id: "R54",
        method: Method::POST,
        path: "/app-passwords",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
    // R55 and R56 (remote-cli plan, rulings 15-17): an API token describes and revokes itself, with any scope. A
    // session is refused (`not_allowed`): the routes are for API tokens only.
    RouteInfo {
        id: "R55",
        method: Method::GET,
        path: "/tokens/current",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::AnyScope,
        step_up: StepUp::No,
    },
    RouteInfo {
        id: "R56",
        method: Method::DELETE,
        path: "/tokens/current",
        auth: RouteAuth::Bearer,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::AnyScope,
        step_up: StepUp::No,
    },
    // The self-delete (plan offboard, ruling C6): a session of the user with step-up; no impersonation session and no
    // API token.
    RouteInfo {
        id: "R57",
        method: Method::DELETE,
        path: "/me",
        auth: RouteAuth::Step,
        limit: LimitClass::G,
        limited: LimitedKinds::No,
        api_token: ApiTokenUse::No,
        step_up: StepUp::Always,
    },
];

/// What the routes share. The settings, the throttle and the timer are those of [`HttpState::auth`].
#[derive(Clone)]
pub struct HttpState {
    /// The start-time settings.
    pub settings: Arc<AuthSettings>,
    /// The counters of spec 14.2.
    pub throttle: Arc<Throttle>,
    /// The clock and the waits.
    pub timer: Arc<dyn Timer>,
    /// The hub: its allowed origins are the list of spec 11.1, check 2.
    pub hub: Arc<Hub>,
    /// The auth service.
    pub auth: Arc<Auth>,
    /// Which peers each request may come from, over plain HTTP.
    pub(crate) plain_http: PlainHttpPeers,
}

/// A marker that a listener of TLS puts in the extensions of each request that it serves. A request with no marker
/// came in over plain HTTP (the safe reading when a listener forgets it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsTransport;

/// Which peers may use a route that reads or gives a session, over plain HTTP. The rule reads the transport of the
/// request (the [`TlsTransport`] marker) and its socket peer: never `X-Forwarded-For`, never the `Origin` as a proof
/// and never the public URL. A request that came in over TLS is not limited, and a loopback peer always passes.
/// `serve` takes [`PlainHttpPeers::LoopbackAndProxies`] with the ranges of `http.trustedProxy`. `ferrobase dev` takes
/// [`PlainHttpPeers::LoopbackAnd`] with the devices of `--lan`, so that its LAN listener serves a phone and no other
/// host. No value lets each peer in, except a trusted range that holds each address (the start of `serve` warns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlainHttpPeers {
    /// The rule of `dev`: from a peer that is not loopback, a request with an `Origin` (a browser) is refused, and a
    /// request with no `Origin` (a native client) passes only when the peer is in the list.
    LoopbackAnd(Vec<std::net::IpAddr>),
    /// The rule of `serve`: a peer in one of the ranges (a trusted proxy, which ends TLS in front of the server) passes,
    /// with or without an `Origin`. Each other peer that is not loopback is refused.
    LoopbackAndProxies(Vec<ipnet::IpNet>),
}

impl PlainHttpPeers {
    /// Loopback peers only: the default of each router, so that a server that does not give its rule refuses each
    /// other peer.
    #[must_use]
    pub fn loopback_only() -> PlainHttpPeers {
        PlainHttpPeers::LoopbackAnd(Vec::new())
    }

    /// True when a request from the socket peer `peer` may go on: `tls` is true when the listener put the
    /// [`TlsTransport`] marker on it, `has_origin` when it has an `Origin` header. The one rule of `/api/auth`, of the
    /// routes of an app, of the files routes and of the sync socket of `serve`.
    #[must_use]
    pub fn allows(&self, peer: std::net::IpAddr, tls: bool, has_origin: bool) -> bool {
        if tls {
            return true;
        }
        let peer = peer.to_canonical();
        if peer.is_loopback() {
            return true;
        }
        match self {
            PlainHttpPeers::LoopbackAnd(listed) => !has_origin && listed.iter().any(|device| device.to_canonical() == peer),
            PlainHttpPeers::LoopbackAndProxies(ranges) => address::is_trusted(peer, ranges),
        }
    }
}

impl HttpState {
    /// The state of `auth` and `hub`.
    #[must_use]
    pub fn new(auth: Arc<Auth>, hub: Arc<Hub>) -> HttpState {
        HttpState {
            settings: auth.settings().clone(),
            throttle: auth.throttle().clone(),
            timer: auth.timer().clone(),
            hub,
            auth,
            plain_http: PlainHttpPeers::loopback_only(),
        }
    }

    /// This state with `policy` for the requests that come in over plain HTTP. With no call, loopback only.
    #[must_use]
    pub fn with_plain_http(mut self, policy: PlainHttpPeers) -> HttpState {
        self.plain_http = policy;
        self
    }
}

/// The router of `/api/auth`, for [`api`] to nest. Each route runs behind `guard::guard`; a path that no route
/// takes is 404 `not_found`, as JSON.
pub fn router(state: HttpState) -> Router {
    router_with(state, Router::new())
}

/// [`router`] with more routes behind the same guard. Only the test helpers give more routes (the test route of the
/// feature `test-routes`), so that the router of the binary never has them, whatever the features of the build.
pub(crate) fn router_with(state: HttpState, extra: Router<HttpState>) -> Router {
    session_routes::routes()
        .merge(admin_routes::routes())
        .merge(invite_routes::routes())
        .merge(account_routes::routes())
        .merge(mfa_routes::routes())
        .merge(otp_routes::routes())
        .merge(token_routes::routes())
        .merge(app_password_routes::routes())
        .merge(impersonate_routes::routes())
        .merge(oauth_routes::routes())
        .merge(open_routes::routes())
        .merge(extra)
        // A method that the path does not have is no route either: 404 `not_found` as JSON, not an empty 405 (spec 11:
        // each answer is JSON; plan Task 36).
        .method_not_allowed_fallback(no_such_method)
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(state.clone(), guard::guard))
        .with_state(state)
}

/// `/api/auth` and each other path below `/api/`, which answers 404 `not_found` as JSON and not the page of the web app
/// (spec 11). Serve it with `into_make_service_with_connect_info::<SocketAddr>()`: the guard reads the peer address.
pub fn api(state: HttpState) -> Router {
    api_with(state, Router::new())
}

/// [`api`] without the route `/api/{*rest}`: for a server whose own router has that route and answers with
/// [`not_found_answer`] for a path that no package serves. `/api`, `/api/` and `/api/auth` keep their answers.
pub fn api_without_rest(state: HttpState) -> Router {
    api_shaped(state, Router::new(), false)
}

/// [`api`] with the more routes of [`router_with`].
pub(crate) fn api_with(state: HttpState, extra: Router<HttpState>) -> Router {
    api_shaped(state, extra, true)
}

/// The router of [`api`]; `rest` says if it has the route `/api/{*rest}`.
fn api_shaped(state: HttpState, extra: Router<HttpState>, rest: bool) -> Router {
    let router = Router::new().nest("/api/auth", router_with(state, extra)).route("/api", any(not_found)).route("/api/", any(not_found));
    if rest { router.route("/api/{*rest}", any(not_found)) } else { router }
}

/// The answer of `/api/{*rest}`: no route has this path. A router that has that route in place of [`api`] gives it for
/// a path that no package serves.
#[must_use]
pub fn not_found_answer() -> AuthError {
    AuthError::new("not_found", 404, "no route has this path")
}

/// [`api_without_rest`] with the test route `POST /api/auth/_test/clock` (feature `test-support`), which moves `clock`. Only the
/// binary `ferrobase-test` serves it: the binary `ferrobase` serves [`api`], whatever the features of the build.
///
/// The body is `{"advanceMs": <ms>}`; the answer is `{"now": <ms>}`, the new time.
#[cfg(feature = "test-support")]
pub fn api_with_clock(state: HttpState, clock: crate::test_support::ShiftedClock) -> Router {
    use axum::{Json, routing::post};

    /// The body of the clock route.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Advance {
        advance_ms: i64,
    }

    // A negative number moves the clock back.
    let route = post(move |guard::JsonBody(body): guard::JsonBody<Advance>| {
        let clock = clock.clone();
        async move {
            use ferrobase_data::Clock as _;
            Json(serde_json::json!({"now": clock.set(clock.now_ms().saturating_add(body.advance_ms))}))
        }
    });
    // `POST /api/auth/_test/mails-settled`: ends when each mail task that started so far has ended, the task of each
    // R22 request included (`Auth::mails_settled`). A test then reads the capture file once, and waits on no event of
    // the file system.
    let mails = post(|axum::extract::State(state): axum::extract::State<HttpState>| async move {
        state.auth.mails_settled().await;
        Json(serde_json::json!({}))
    });
    // Like `api_without_rest`: the one server that serves this router has the route `/api/{*rest}` in its router of routes.
    api_shaped(state, Router::new().route("/_test/clock", route).route("/_test/mails-settled", mails), false)
}

async fn not_found() -> AuthError {
    not_found_answer()
}

/// The answer to a method that the route's path does not have.
async fn no_such_method() -> AuthError {
    AuthError::new("not_found", 404, "no route has this method and path")
}
