//! agent-memory: persistent memory and a code map for Claude Code.
//!
//! This crate replaces the TypeScript implementation step by step, keeping
//! the same data formats (SQLite schema, `.agentmem/`) and the same CLI,
//! hooks and MCP tools.

pub mod auth;
pub mod claude;
pub mod claude_pid;
pub mod cli_code;
pub mod cli_memory;
pub mod code;
pub mod config;
pub mod hook;
pub mod http;
pub mod mcp;
pub mod memory;
pub mod worker;
