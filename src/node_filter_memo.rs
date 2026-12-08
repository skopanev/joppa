//! Part of the node filter: the memo of one read. A list read and `bind` run inside `scoped`,
//! and the read then runs the SQL of each distinct child filter, walk and set filter, and the
//! dependency facts, one time. The memo lives only in the task of one read, so no read sees
//! the rows of another read.
use anyhow::Result;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

tokio::task_local! {
    /// The value of each key in the current read.
    static MEMO: RefCell<HashMap<String, Box<dyn Any + Send>>>;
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
    kept(key, read).await
}

/// The value of `key` from the memo, else from `read`, which the memo then keeps.
pub async fn kept<T, F>(key: String, read: F) -> Result<T>
where
    T: Clone + Send + 'static,
    F: Future<Output = Result<T>>,
{
    let hit = MEMO.try_with(|memo| {
        let memo = memo.borrow();
        memo.get(&key).and_then(|v| v.downcast_ref::<T>()).cloned()
    });
    if let Ok(Some(value)) = hit {
        return Ok(value);
    }
    let value = read.await?;
    let _ = MEMO.try_with(|memo| memo.borrow_mut().insert(key, Box::new(value.clone())));
    Ok(value)
}
