#![forbid(unsafe_code)]

//! The v2 `paginate()` page math moved to `pidash_services::paginator`.

pub use pidash_services::paginator::{v2_page, V2Page, V2PageError};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_first_page_cursors() {
        let page = v2_page(None, 2500).expect("page");
        assert_eq!(page.page_size, 1000);
        assert_eq!((page.start, page.end), (0, 1000));
        assert_eq!(page.prev_cursor, "1000:-1:0");
        assert_eq!(page.cursor, "1000:0:0");
        assert_eq!(page.next_cursor, Some("1000:1:0".to_owned()));
        assert!(!page.prev_page_results);
        assert!(page.next_page_results);
        assert_eq!(page.total_pages, 3);
    }

    #[test]
    fn v2_last_page_has_no_next() {
        let page = v2_page(Some("1000:2:0"), 2500).expect("page");
        assert_eq!((page.start, page.end), (2000, 2500));
        assert_eq!(page.next_cursor, None);
        assert!(page.prev_page_results);
        assert!(!page.next_page_results);
    }

    #[test]
    fn v2_bad_cursor_and_zero_page_are_500s() {
        assert!(v2_page(Some("nope"), 10).is_err());
        assert!(v2_page(Some("0:0:0"), 10).is_err());
    }

    #[test]
    fn v2_huge_cursor_saturates_to_empty_page() {
        // Python ints are unbounded: an out-of-range cursor is an empty
        // 200 page, not a panic or a wrapped negative OFFSET.
        let page = v2_page(Some("1000:9223372036854775807:0"), 2500).expect("page");
        assert_eq!((page.start, page.end), (2500, 2500));
        assert_eq!(page.next_cursor, None);
    }
}
