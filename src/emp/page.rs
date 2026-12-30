//! The Spring-Data page envelope every OICP pull comes back in.

use serde::{Deserialize, Serialize};

use crate::types::{Extensions, StatusCode, Validate, Validator, ViolationCode, validate_fields};

/// How a page's `pageable` block describes the sort applied.
///
/// Hubject's backend is Spring Data, and this block leaks through. Nothing in OICP depends on it,
/// so it is decoded and preserved rather than interpreted.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Sort {
    /// Whether the results are sorted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sorted: Option<bool>,
    /// Whether the sort is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty: Option<bool>,
    /// Whether the results are unsorted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsorted: Option<bool>,
}

/// The paging parameters the server echoes back.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Pageable {
    /// How the results were sorted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Sort>,
    /// Items per page.
    #[serde(rename = "pageSize", default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    /// The page number.
    #[serde(rename = "pageNumber", default, skip_serializing_if = "Option::is_none")]
    pub page_number: Option<u32>,
    /// The offset of this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Whether the response is paginated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paged: Option<bool>,
    /// Whether the response is unpaginated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpaged: Option<bool>,
}

/// One page of a paginated OICP pull.
///
/// # Why pulls are paginated and pushes are not
///
/// A CPO pushes its own fleet; an EMP pulls **everyone's**. A single unfiltered `PullEvseData`
/// covers the charging points of every operator the EMP has a contract with across Europe —
/// hundreds of thousands of records. The spec's answer is `?page=0&size=20` on the query string,
/// with this envelope in the response.
///
/// The client crawls these for you, one page in memory at a time. Use this type directly only when
/// you want the page metadata.
///
/// Spec: the response bodies of `eRoamingEVSEData` and `eRoamingChargeDetailRecords`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Page<T> {
    /// The records on this page.
    pub content: Vec<T>,
    /// The number of this page, counting from zero.
    pub number: u32,
    /// The page size that was asked for.
    pub size: u32,
    /// How many records the whole query matches.
    #[serde(rename = "totalElements")]
    pub total_elements: u64,
    /// How many pages the whole query covers.
    #[serde(rename = "totalPages")]
    pub total_pages: u32,
    /// Whether this is the first page.
    pub first: bool,
    /// Whether this is the last page.
    pub last: bool,
    /// How many records are on this page.
    #[serde(rename = "numberOfElements")]
    pub number_of_elements: u32,
    /// Whether the result set is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty: Option<bool>,
    /// The paging parameters, echoed back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pageable: Option<Pageable>,
    /// Whether the query itself succeeded.
    #[serde(rename = "StatusCode", default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<StatusCode>,
    /// Undocumented fields, preserved verbatim.
    #[serde(flatten, default, skip_serializing_if = "Extensions::is_empty")]
    pub extensions: Extensions,
}

impl<T> Page<T> {
    /// The failure this page reports, if it is an error answer in the shape of a page.
    #[must_use]
    pub fn failure(&self) -> Option<&StatusCode> {
        self.status_code.as_ref().filter(|status| !status.is_success())
    }

    /// Whether to fetch another page after this one, which was asked for as page `asked` and
    /// carried `records` records.
    ///
    /// A page says twice whether there is more, in `last` and in `totalPages`, and the two can
    /// disagree. Believing `last` could end a crawl early with every count reading as success, or
    /// never end it. So `totalPages` decides whenever it is known, `last` decides when it is not,
    /// an empty page always ends the crawl, and a disagreement is reported.
    #[must_use]
    pub fn after(&self, asked: u32, records: usize) -> PageStep {
        let counted = self.total_pages > 0;
        let more_by_count = counted && asked + 1 < self.total_pages;
        let more_by_flag = !self.last;
        let more = records > 0 && if counted { more_by_count } else { more_by_flag };
        let complaint = if records == 0 && (more_by_flag || more_by_count) {
            Some(format!("page {asked} of {} is empty but not the last", self.total_pages))
        } else if counted && more_by_flag != more_by_count {
            Some(format!("last is {} on page {asked} of {}", self.last, self.total_pages))
        } else {
            None
        };
        PageStep { next: more.then_some(asked + 1), complaint }
    }

    /// The records, consuming the page.
    #[must_use]
    pub fn into_content(self) -> Vec<T> {
        self.content
    }

    /// Applies a fallible `f` to every record, stopping at the first failure.
    ///
    /// # Errors
    ///
    /// Whatever `f` returns.
    pub fn try_map<U, E>(self, f: impl FnMut(T) -> Result<U, E>) -> Result<Page<U>, E> {
        let (envelope, content) = self.split();
        Ok(envelope.with(content.into_iter().map(f).collect::<Result<_, E>>()?))
    }

    /// Applies `f` to every record, keeping those for which it returns `Some`.
    pub fn filter_map<U>(self, f: impl FnMut(T) -> Option<U>) -> Page<U> {
        let (envelope, content) = self.split();
        envelope.with(content.into_iter().filter_map(f).collect())
    }

    fn split(self) -> (Page<core::convert::Infallible>, Vec<T>) {
        (
            Page {
                content: vec![],
                number: self.number,
                size: self.size,
                total_elements: self.total_elements,
                total_pages: self.total_pages,
                first: self.first,
                last: self.last,
                number_of_elements: self.number_of_elements,
                empty: self.empty,
                pageable: self.pageable,
                status_code: self.status_code,
                extensions: self.extensions,
            },
            self.content,
        )
    }

    fn with<U>(self, content: Vec<U>) -> Page<U> {
        Page {
            content,
            number: self.number,
            size: self.size,
            total_elements: self.total_elements,
            total_pages: self.total_pages,
            first: self.first,
            last: self.last,
            number_of_elements: self.number_of_elements,
            empty: self.empty,
            pageable: self.pageable,
            status_code: self.status_code,
            extensions: self.extensions,
        }
    }
}

/// Where a crawl goes after a page. See [`Page::after`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageStep {
    /// The page to fetch next, or `None` at the end.
    pub next: Option<u32>,
    /// How the page's paging fields contradict each other, if they do.
    pub complaint: Option<String>,
}

impl<T: Validate> Validate for Page<T> {
    fn validate_in(&self, v: &mut Validator) {
        // The counts have to agree with the content, or a crawler cannot tell whether it has
        // seen everything.
        if self.number_of_elements as usize != self.content.len() {
            v.report_at(
                "numberOfElements",
                ViolationCode::Inconsistent,
                format!(
                    "the page says {} records but carries {}",
                    self.number_of_elements,
                    self.content.len()
                ),
            );
        }
        if self.total_pages > 0 && self.number >= self.total_pages {
            v.report_at(
                "number",
                ViolationCode::OutOfRange,
                format!("this is page {} of {}", self.number, self.total_pages),
            );
        }
        if self.last != (self.total_pages == 0 || self.number + 1 >= self.total_pages) {
            v.report_at(
                "last",
                ViolationCode::Inconsistent,
                format!(
                    "last is {} on page {} of {}; a crawler that trusts it will stop early or loop",
                    self.last, self.number, self.total_pages
                ),
            );
        }
        if self.first != (self.number == 0) {
            v.report_at(
                "first",
                ViolationCode::Inconsistent,
                format!("first is {} on page {}", self.first, self.number),
            );
        }
        validate_fields!(self, v, content as "content", status_code as "StatusCode");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(number: u32, total_pages: u32, content: Vec<u32>) -> Page<u32> {
        Page {
            number_of_elements: u32::try_from(content.len()).unwrap(),
            content,
            number,
            size: 20,
            total_elements: u64::from(total_pages) * 20,
            total_pages,
            first: number == 0,
            last: number + 1 >= total_pages,
            empty: None,
            pageable: None,
            status_code: None,
            extensions: Extensions::new(),
        }
    }

    #[test]
    fn a_crawl_visits_every_page_once() {
        let mut visited = vec![];
        let mut next = Some(0);
        while let Some(current) = next {
            visited.push(current);
            let step = page(current, 3, vec![1, 2]).after(current, 2);
            assert_eq!(step.complaint, None);
            next = step.next;
        }
        assert_eq!(visited, [0, 1, 2]);
    }

    #[test]
    fn the_count_outranks_the_last_flag_and_the_contradiction_is_reported() {
        let mut early = page(0, 3, vec![1]);
        early.last = true;
        let step = early.after(0, 1);
        assert_eq!(step.next, Some(1), "stopping here would look like success");
        assert!(step.complaint.is_some());

        let mut endless = page(2, 3, vec![1]);
        endless.last = false;
        let step = endless.after(2, 1);
        assert_eq!(step.next, None);
        assert!(step.complaint.is_some());
    }

    #[test]
    fn without_a_count_the_flag_decides_and_an_empty_page_ends_it() {
        let mut uncounted = page(0, 0, vec![1]);
        uncounted.last = false;
        assert_eq!(uncounted.after(0, 1), PageStep { next: Some(1), complaint: None });
        let step = uncounted.after(4, 0);
        assert_eq!(step.next, None, "asking for the same nothing again never ends");
        assert!(step.complaint.is_some());
    }

    #[test]
    fn page_counts_that_contradict_the_content_are_reported() {
        let mut p = page(0, 1, vec![1, 2]);
        assert!(p.validate().is_ok());

        p.number_of_elements = 5;
        assert_eq!(p.validate().unwrap_err().as_slice()[0].pointer, "/numberOfElements");
    }

    #[test]
    fn a_last_flag_that_would_truncate_a_crawl_is_reported() {
        let mut p = page(0, 3, vec![1]);
        p.last = true; // …on page 0 of 3: a crawler would stop after a third of the data.
        let err = p.validate().unwrap_err();
        assert_eq!(err.as_slice()[0].pointer, "/last");
    }

    #[test]
    fn an_empty_result_set_is_a_single_last_page() {
        let p = page(0, 0, vec![]);
        assert!(p.last);
        assert_eq!(p.after(0, 0), PageStep { next: None, complaint: None });
        assert!(p.validate().is_ok());
    }
}
