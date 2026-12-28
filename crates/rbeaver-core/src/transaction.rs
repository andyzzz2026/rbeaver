//! Pure-Rust transaction state machine for per-session Auto/Manual tracking.

use crate::sql::is_mutating_statement;

/// Transaction commit mode for an active database session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TransactionMode {
    #[default]
    Auto,
    Manual,
}

/// Tracks the transaction lifecycle and uncommitted DML count for one session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransactionState {
    pub mode: TransactionMode,
    pub pending_statements: usize,
    pub pending_affected_rows: u64,
    pub in_transaction: bool,
}

impl TransactionState {
    pub const fn new_auto() -> Self {
        Self {
            mode: TransactionMode::Auto,
            pending_statements: 0,
            pending_affected_rows: 0,
            in_transaction: false,
        }
    }

    pub const fn new_manual() -> Self {
        Self {
            mode: TransactionMode::Manual,
            pending_statements: 0,
            pending_affected_rows: 0,
            in_transaction: false,
        }
    }

    pub const fn is_auto_commit(&self) -> bool {
        matches!(self.mode, TransactionMode::Auto)
    }

    pub const fn has_uncommitted(&self) -> bool {
        self.pending_statements > 0 || self.in_transaction
    }

    /// Updates transaction state after a SQL statement succeeds on the server.
    pub fn record_statement(&mut self, sql: &str, affected_rows: Option<u64>) {
        let keywords = leading_keywords(sql, 3);
        let Some(first) = keywords.first().map(String::as_str) else {
            return;
        };

        match first {
            "COMMIT" => {
                // `COMMIT`, `COMMIT WORK`, `COMMIT TRANSACTION`
                self.on_commit();
                return;
            }
            "ROLLBACK" => {
                // `ROLLBACK TO [SAVEPOINT] <name>` does NOT end the transaction.
                let is_savepoint_rollback = keywords.get(1).is_some_and(|k| k == "TO");
                if !is_savepoint_rollback {
                    self.on_rollback();
                }
                return;
            }
            "BEGIN" => {
                self.in_transaction = true;
                return;
            }
            "START" if keywords.get(1).is_some_and(|k| k == "TRANSACTION") => {
                self.in_transaction = true;
                return;
            }
            _ => {}
        }

        if (self.mode == TransactionMode::Manual || self.in_transaction) && is_mutating_statement(sql)
        {
            self.in_transaction = true;
            self.pending_statements = self.pending_statements.saturating_add(1);
            self.pending_affected_rows = self
                .pending_affected_rows
                .saturating_add(affected_rows.unwrap_or(0));
        }
    }

    /// Records a batch of statements executed via the Data Grid SQL Preview dialog.
    pub fn record_grid_persist(&mut self, statement_count: usize, affected_rows: u64) {
        if (self.mode == TransactionMode::Manual || self.in_transaction) && statement_count > 0 {
            self.in_transaction = true;
            self.pending_statements = self.pending_statements.saturating_add(statement_count);
            self.pending_affected_rows =
                self.pending_affected_rows.saturating_add(affected_rows);
        }
    }

    pub fn on_commit(&mut self) {
        self.pending_statements = 0;
        self.pending_affected_rows = 0;
        self.in_transaction = false;
    }

    pub fn on_rollback(&mut self) {
        self.pending_statements = 0;
        self.pending_affected_rows = 0;
        self.in_transaction = false;
    }

    pub fn on_mode_changed(&mut self, mode: TransactionMode) {
        self.mode = mode;
        if mode == TransactionMode::Auto {
            self.pending_statements = 0;
            self.pending_affected_rows = 0;
            self.in_transaction = false;
        }
    }
}

/// Extracts up to `max_count` leading ASCII SQL keywords, skipping whitespace and comments.
fn leading_keywords(sql: &str, max_count: usize) -> Vec<String> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::with_capacity(max_count);

    while i < len && out.len() < max_count {
        // Skip whitespace and SQL comments (`--`, `#`, `/* ... */`).
        while i < len {
            if bytes[i].is_ascii_whitespace() {
                i += 1;
            } else if bytes[i] == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            } else if bytes[i] == b'#' {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                i += 2;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            } else {
                break;
            }
        }

        if i >= len || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            break;
        }
        let start = i;
        i += 1;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        out.push(sql[start..i].to_ascii_uppercase());
    }

    out
}
