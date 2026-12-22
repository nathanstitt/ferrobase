//! The integration tests of ferrobase-migrate, in one test binary: each module is one former test file.

mod property;
mod support;

mod app_users;
mod compare;
mod ddl;
mod file;
mod file_column;
mod file_refs_migrate;
mod generate;
mod generate_property;
mod generate_search;
mod ledger_down;
mod lex;
mod links;
mod normal_form;
mod operation;
mod order;
mod private_tables;
mod run;
mod search_shape;
mod shape;
mod shape_ddl;
mod sql;
