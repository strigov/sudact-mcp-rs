//! Доступ к sudact: очередь, частота, повторы, выключатель, опрос `doc_ajax`.
//!
//! Всё, что знает про адреса, параметры и причуды сайта, находится здесь.

pub mod source;

pub use source::{AjaxInterpreter, Upstream};
