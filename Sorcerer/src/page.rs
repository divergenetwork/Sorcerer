//! A page of a list: every lister of the tool answers one.
//!
//! A list is sorted, and a caller asks for a part of it: at most
//! `count` items, after one item, before another, or between two. The
//! answer says whether there is more either side, so a caller pages by
//! asking again with `after` the last item it was answered.

use serde_json::{Map, Value, json};

/// How many items a list answers where `count` is absent.
pub const COUNT: u64 = 50;

/// The part of a list that is asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked<'a> {
    /// Only what is after this item, by what names an item in its
    /// list.
    pub after: Option<&'a str>,
    /// Only what is before this item.
    pub before: Option<&'a str>,
    /// At most this many. Absent, [`COUNT`].
    pub count: Option<u64>,
}

/// Where a cursor stands in a sorted list: how many items are before
/// it, and the index of the first item after it.
pub type Placed = Result<(usize, usize), String>;

/// Where `cursor` stands among `sorted`, by each item's `key`, which
/// the list is sorted by. A cursor that is no item's key still stands
/// between two.
pub fn by_key<T>(sorted: &[T], cursor: &str, key: impl Fn(&T) -> &str) -> Placed {
    Ok((sorted.partition_point(|item| key(item) < cursor), sorted.partition_point(|item| key(item) <= cursor)))
}

/// The page of `sorted` that is `asked` for, and whether there is more
/// before it and after it. The rules:
///
/// 1. Only what is after `after` and before `before` is in reach.
/// 2. With `before` and no `after`, the page is the LAST `count` in
///    reach: the page that ends just before `before`.
/// 3. Otherwise it is the FIRST `count` in reach.
/// 4. Either way it is in the list's order.
/// 5. A `count` of `0` is refused: it asks for nothing.
pub fn cut<T>(sorted: Vec<T>, asked: Asked<'_>, place: impl Fn(&[T], &str) -> Placed) -> Result<(Vec<T>, bool, bool), String> {
    // Rule 5.
    if asked.count == Some(0) {
        return Err("`count` is how many to answer at most, and is at least 1".to_string());
    }
    let count = usize::try_from(asked.count.unwrap_or(COUNT)).unwrap_or(usize::MAX);
    // Rule 1.
    let lower = match asked.after {
        Some(after) => place(&sorted, after)?.1,
        None => 0,
    };
    let upper = match asked.before {
        Some(before) => place(&sorted, before)?.0,
        None => sorted.len(),
    }
    .max(lower);
    // Rules 2 and 3.
    let taken = (upper - lower).min(count);
    let start = if asked.before.is_some() && asked.after.is_none() { upper - taken } else { lower };
    let total = sorted.len();
    Ok((sorted.into_iter().skip(start).take(taken).collect(), start > 0, start + taken < total))
}

/// A page, as a lister answers it: the items under `name`, then
/// `more_before` and `more_after`.
pub fn answered(name: &str, items: Vec<Value>, more_before: bool, more_after: bool) -> Value {
    let mut answer = Map::new();
    answer.insert(name.to_string(), Value::Array(items));
    answer.insert("more_before".to_string(), json!(more_before));
    answer.insert("more_after".to_string(), json!(more_after));
    Value::Object(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page of `a` to `e` that is asked for.
    fn asked(after: Option<&str>, before: Option<&str>, count: Option<u64>) -> (Vec<&'static str>, bool, bool) {
        cut(vec!["a", "b", "c", "d", "e"], Asked { after, before, count }, |sorted, cursor| by_key(sorted, cursor, |item| item)).expect("a page")
    }

    #[test]
    fn a_page_of_a_list() {
        // The whole list, and its first two.
        assert_eq!(asked(None, None, None), (vec!["a", "b", "c", "d", "e"], false, false));
        assert_eq!(asked(None, None, Some(2)), (vec!["a", "b"], false, true));
        // The page after one, and the last page.
        assert_eq!(asked(Some("b"), None, Some(2)), (vec!["c", "d"], true, true));
        assert_eq!(asked(Some("d"), None, Some(2)), (vec!["e"], true, false));
        // The page before one is the one that ends just before it.
        assert_eq!(asked(None, Some("e"), Some(2)), (vec!["c", "d"], true, true));
        assert_eq!(asked(None, Some("b"), Some(2)), (vec!["a"], false, true));
        // Between two, from the first.
        assert_eq!(asked(Some("a"), Some("e"), Some(2)), (vec!["b", "c"], true, true));
        // A cursor that is no item still marks a place.
        assert_eq!(asked(Some("bb"), None, Some(1)), (vec!["c"], true, true));
        // Nothing in reach, and a reach that is back to front.
        assert_eq!(asked(Some("e"), None, None), (vec![], true, false));
        assert_eq!(asked(Some("d"), Some("b"), None), (vec![], true, true));
    }

    #[test]
    fn a_count_of_nothing_is_refused() {
        assert!(cut(vec!["a"], Asked { count: Some(0), ..Asked::default() }, |sorted, cursor| by_key(sorted, cursor, |item| item)).is_err());
    }

    #[test]
    fn a_page_is_answered_with_what_is_either_side() {
        assert_eq!(answered("accounts", vec![json!(1)], false, true), json!({ "accounts": [1], "more_before": false, "more_after": true }));
    }
}
