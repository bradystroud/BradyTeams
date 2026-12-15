use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

#[derive(Debug, Clone, Default)]
pub struct PropfindResponse {
    pub href: String,
    pub displayname: Option<String>,
    pub calendar_color: Option<String>,
    pub resource_type_calendar: bool,
    pub supports_vevent: bool,
    pub writable: bool,
    pub current_user_principal: Option<String>,
    pub calendar_home_set: Option<String>,
    pub calendar_user_addresses: Vec<String>,
    pub schedule_outbox: Option<String>,
    pub getctag: Option<String>,
}

pub fn parse_multistatus(xml: &str) -> Vec<PropfindResponse> {
    let mut reader = Reader::from_str(xml);
    let mut responses = Vec::new();
    let mut current = PropfindResponse::default();
    let mut in_response = false;
    let mut buf = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut text = String::new();
    while let Ok(event) = reader.read_event_into(&mut buf) {
        match event {
            Event::Text(t) => text.push_str(&t),
            Event::CData(t) => text.push_str(&t),
            Event::GeneralRef(reference) => push_reference(&mut text, &reference),
            Event::Start(e) => {
                note_multistatus_text(&mut current, &path, in_response, &mut text);
                let local = local_name(e.name().as_ref());
                path.push(local.clone());
                if local == "response" {
                    in_response = true;
                    current = PropfindResponse::default();
                }
                if local == "calendar" && path.iter().any(|p| p == "resourcetype") {
                    current.resource_type_calendar = true;
                }
                if local == "comp" && names_vevent(&e) {
                    current.supports_vevent = true;
                }
            }
            Event::Empty(e) => {
                note_multistatus_text(&mut current, &path, in_response, &mut text);
                let local = local_name(e.name().as_ref());
                if local == "calendar" && path.iter().any(|p| p == "resourcetype") {
                    current.resource_type_calendar = true;
                }
                if local == "comp" && names_vevent(&e) {
                    current.supports_vevent = true;
                }
                if local == "write" || local == "write-content" || local == "all" {
                    if path.iter().any(|p| p == "current-user-privilege-set") {
                        current.writable = true;
                    }
                }
            }
            Event::End(e) => {
                note_multistatus_text(&mut current, &path, in_response, &mut text);
                let local = local_name(e.name().as_ref());
                if local == "response" && in_response {
                    responses.push(std::mem::take(&mut current));
                    in_response = false;
                }
                path.pop();
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    responses
}

fn note_multistatus_text(
    current: &mut PropfindResponse,
    path: &[String],
    in_response: bool,
    pending: &mut String,
) {
    let Some(text) = take_text(pending) else {
        return;
    };
    if !in_response {
        return;
    }
    match path.last().map(String::as_str).unwrap_or_default() {
        "href" => {
            if path.iter().any(|p| p == "current-user-principal") {
                current.current_user_principal = Some(text);
            } else if path.iter().any(|p| p == "calendar-home-set") {
                current.calendar_home_set = Some(text);
            } else if path.iter().any(|p| p == "calendar-user-address-set") {
                current.calendar_user_addresses.push(text);
            } else if path.iter().any(|p| p == "schedule-outbox-URL") {
                current.schedule_outbox = Some(text);
            } else if current.href.is_empty() {
                current.href = text;
            }
        }
        "displayname" => current.displayname = Some(text),
        "calendar-color" | "color" => current.calendar_color = Some(text),
        "getctag" | "getetag" => current.getctag = Some(text.trim_matches('"').to_owned()),
        _ => {}
    }
}

fn names_vevent(element: &BytesStart<'_>) -> bool {
    element.attributes().flatten().any(|attr| {
        local_name(attr.key.as_ref()) == "name"
            && attr
                .normalized_value(XmlVersion::Implicit1_0)
                .map(|v| v.eq_ignore_ascii_case("VEVENT"))
                .unwrap_or(false)
    })
}

pub fn parse_calendar_query(xml: &str) -> Vec<(String, Option<String>, String)> {
    // href, etag, calendar-data
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut item = CalendarItem::default();
    let mut in_response = false;
    let mut path: Vec<String> = Vec::new();
    let mut buf = Vec::new();
    let mut text = String::new();
    while let Ok(event) = reader.read_event_into(&mut buf) {
        match event {
            Event::Text(t) => text.push_str(&t),
            Event::CData(t) => text.push_str(&t),
            Event::GeneralRef(reference) => push_reference(&mut text, &reference),
            Event::Start(e) => {
                note_calendar_text(&mut item, &path, in_response, &mut text);
                let local = local_name(e.name().as_ref());
                path.push(local.clone());
                if local == "response" {
                    in_response = true;
                    item = CalendarItem::default();
                }
            }
            Event::Empty(_) => note_calendar_text(&mut item, &path, in_response, &mut text),
            Event::End(e) => {
                note_calendar_text(&mut item, &path, in_response, &mut text);
                let local = local_name(e.name().as_ref());
                if local == "response" && in_response {
                    if !item.data.is_empty() {
                        out.push((item.href.clone(), item.etag.clone(), item.data.clone()));
                    }
                    in_response = false;
                }
                path.pop();
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

#[derive(Default)]
struct CalendarItem {
    href: String,
    etag: Option<String>,
    data: String,
}

fn note_calendar_text(
    item: &mut CalendarItem,
    path: &[String],
    in_response: bool,
    pending: &mut String,
) {
    let Some(text) = take_text(pending) else {
        return;
    };
    if !in_response {
        return;
    }
    match path.last().map(String::as_str).unwrap_or_default() {
        "href" if item.href.is_empty() => item.href = text,
        "getetag" => item.etag = Some(text.trim_matches('"').to_owned()),
        "calendar-data" => item.data.push_str(&text),
        _ => {}
    }
}

/// The reader reports the text of one element in pieces: plain text, CDATA sections and each
/// `&...;` reference are events of their own. The pieces are joined in `pending` and read as one
/// text when the next tag comes; white space around the whole text is dropped then, never
/// around a piece.
fn take_text(pending: &mut String) -> Option<String> {
    let text = pending.trim_matches([' ', '\t', '\r', '\n']).to_owned();
    pending.clear();
    (!text.is_empty()).then_some(text)
}

/// A reference to an entity this parser does not know adds nothing: the document's DTD is
/// never read, so only character references and the five entities of XML have a value.
fn push_reference(text: &mut String, reference: &BytesRef<'_>) {
    match reference.resolve_char_ref() {
        Ok(Some(character)) => text.push(character),
        Ok(None) => text.push_str(resolve_predefined_entity(reference).unwrap_or_default()),
        Err(_) => {}
    }
}

fn local_name(name: &str) -> String {
    let after_ns = name.rsplit('}').next().unwrap_or(name);
    after_ns
        .rsplit(':')
        .next()
        .unwrap_or(after_ns)
        .to_ascii_lowercase()
}

pub fn propfind_body(props: &[&str]) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:x="http://apple.com/ns/ical/">
  <d:prop>
"#,
    );
    for prop in props {
        body.push_str("    ");
        body.push_str(prop);
        body.push('\n');
    }
    body.push_str("  </d:prop>\n</d:propfind>");
    body
}

pub fn calendar_query_body(start: &str, end: &str, expand: bool) -> String {
    let expand_xml = if expand {
        format!(
            r#"      <c:expand start="{start}" end="{end}"/>
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:getetag/>
    <c:calendar-data>
{expand_xml}    </c:calendar-data>
  </d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT">
        <c:time-range start="{start}" end="{end}"/>
      </c:comp-filter>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>"#
    )
}
