//! Part of the node filter: the memo of one read. `bind` runs a read inside `scoped`, and
//! the read then runs the SQL of each distinct child filter and of the blocked nodes one time.
//! The memo lives only in the task of one read, so no read sees the rows of another read.
use anyhow::Result;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

tokio::task_local! {
    /// The addresses of each key in the current read.
    static MEMO: RefCell<HashMap<String, BTreeSet<String>>>;
}

/// Run `work` with an empty memo, or with the memo of the read that runs it.
pub async fn scoped<F: Future>(work: F) -> F::Output {
    match MEMO.try_with(|_| ()) {
        Ok(()) => work.await,
        Err(_) => MEMO.scope(RefCell::default(), work).await,
    }
}

/// The addresses of `key` from the memo, else from `read`, which the memo then keeps.
/// Outside a scope, `read` runs each time.
pub async fn cached<F>(key: String, read: F) -> Result<BTreeSet<String>>
where
    F: Future<Output = Result<BTreeSet<String>>>,
{
    let hit = MEMO.try_with(|memo| memo.borrow().get(&key).cloned());
    if let Ok(Some(set)) = hit {
        return Ok(set);
    }
    let set = read.await?;
    let _ = MEMO.try_with(|memo| memo.borrow_mut().insert(key, set.clone()));
    Ok(set)
}
