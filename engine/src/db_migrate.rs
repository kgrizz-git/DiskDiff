//! Schema migrations (kept out of `db.rs` for the file-size policy).

use rusqlite::TransactionBehavior;

use super::{Store, StoreError, StoreResult, SCHEMA_VERSION};
use crate::schema::{
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
};

impl Store {
    pub(super) fn migrate(&mut self) -> StoreResult<()> {
        let v: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v > SCHEMA_VERSION {
            return Err(StoreError::FutureSchema {
                found: v,
                supported: SCHEMA_VERSION,
            });
        }
        if v == SCHEMA_VERSION {
            super::checkpoint::ensure_secret(self)?;
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Re-read under the write lock: another process may have migrated.
        let v: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v > SCHEMA_VERSION {
            return Err(StoreError::FutureSchema {
                found: v,
                supported: SCHEMA_VERSION,
            });
        }
        if v < SCHEMA_VERSION {
            // One transaction: a crash cannot leave a half-migrated schema.
            let mut body = String::new();
            if v == 0 {
                body.push_str(SCHEMA_V1);
                body.push('\n');
            }
            if v <= 1 {
                body.push_str(SCHEMA_V2);
                body.push('\n');
            }
            if v <= 2 {
                body.push_str(SCHEMA_V3);
                body.push('\n');
            }
            if v <= 3 {
                body.push_str(SCHEMA_V4);
                body.push('\n');
            }
            if v <= 4 {
                body.push_str(SCHEMA_V5);
                body.push('\n');
            }
            if v <= 5 {
                body.push_str(SCHEMA_V6);
                body.push('\n');
            }
            // v7 is ALTER TABLE. A version-7 store must not run it again.
            if v < 7 {
                body.push_str(SCHEMA_V7);
                body.push('\n');
            }
            if v < 8 {
                body.push_str(SCHEMA_V8);
                body.push('\n');
            }
            tx.execute_batch(&format!("{body}\nPRAGMA user_version = {SCHEMA_VERSION};"))?;
        }
        tx.commit()?;
        super::checkpoint::ensure_secret(self)?;
        Ok(())
    }
}
