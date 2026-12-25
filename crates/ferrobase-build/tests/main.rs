//! The integration tests of `ferrobase-build`, in one test binary: each former file of `tests/` is a module, and the
//! helper modules of `tests/support/` are declared once here. The release measurements of CI are the binary `numbers`
//! (`tests/numbers/main.rs`).
mod assets;
mod build;
mod build_identity;
mod cancel;
mod client_imports;
mod client_packages;
mod client_routes;
mod codegen;
mod css;
mod css_ast;
mod depfix;
mod dev_engine;
mod dev_facts;
mod dev_runtime;
mod dev_styles;
mod env;
mod facts;
mod facts_4a;
mod fingerprint;
mod fingerprint_review11;
mod fixture_lock;
mod flow_strip;
mod help;
mod manifest_bundle;
mod module_order;
mod native;
mod native_dev;
mod native_dev_facts;
mod native_dev_numbers;
mod native_dev_shell;
mod native_hermes;
mod native_link_set;
mod native_modules;
mod native_one_members;
mod native_output;
mod native_swc;
mod ota_update;
mod output;
mod packages_module;
mod precheck_corpus;
mod proof;
mod react_compiler;
mod react_compiler_cache;
mod require_condition;
mod resolve;
mod routes;
mod schema;
mod seed_entry;
mod server_client_code;
mod server_module;
mod server_packages;
mod sources;
mod step_modules;
mod tailwind;
mod uniwind_native;
mod updates_only;
mod web_worklets;

#[path = "support/flow_package.rs"]
mod flow_package;
#[path = "support/generate_app.rs"]
mod generate_app;
#[path = "support/hermes_vm.rs"]
mod hermes_vm;
#[path = "support/native_app.rs"]
mod native_app;
#[path = "support/server_one.rs"]
mod server_one;
#[path = "support/worklets.rs"]
mod worklets;
