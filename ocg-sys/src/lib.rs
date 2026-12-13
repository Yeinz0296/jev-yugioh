//! Raw FFI bindings to ocgcore (edo9300/ygopro-core, API v11.0).
#![allow(non_upper_case_globals, non_camel_case_types, non_snake_case)]
#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
