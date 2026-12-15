#[cfg(test)]
mod tests {
    use super::super::xml::{parse_calendar_query, parse_multistatus};

    #[test]
    fn parses_propfind_calendar_collection() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/personal/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>Personal</d:displayname>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
        <c:supported-calendar-component-set>
          <c:comp name="VEVENT"/>
        </c:supported-calendar-component-set>
        <d:current-user-privilege-set>
          <d:privilege><d:write/></d:privilege>
        </d:current-user-privilege-set>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 1);
        assert!(responses[0].resource_type_calendar);
        assert!(responses[0].supports_vevent);
        assert!(responses[0].writable);
        assert_eq!(responses[0].displayname.as_deref(), Some("Personal"));
    }

    #[test]
    fn parses_calendar_query_data() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/personal/abc.ics</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"etag1"</d:getetag>
        <c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
UID:1
SUMMARY:Hi
DTSTART:20260101T100000Z
DTEND:20260101T110000Z
END:VEVENT
END:VCALENDAR</c:calendar-data>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let items = parse_calendar_query(xml);
        assert_eq!(items.len(), 1);
        assert!(items[0].2.contains("UID:1"));
        assert_eq!(items[0].1.as_deref(), Some("etag1"));
    }

    #[test]
    fn entities_and_character_references_keep_their_place_in_the_text() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/a&amp;b/</d:href>
    <d:propstat>
      <d:prop>
        <d:displayname>Tom &amp; Jerry &lt;work&gt; &#x2603;</d:displayname>
        <d:getetag>&quot;etag2&quot;</d:getetag>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].href, "/calendars/joe/a&b/");
        assert_eq!(
            responses[0].displayname.as_deref(),
            Some("Tom & Jerry <work> \u{2603}")
        );
        assert_eq!(responses[0].getctag.as_deref(), Some("etag2"));
    }

    #[test]
    fn an_href_goes_to_the_property_it_is_inside() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/principals/joe/</d:href>
    <d:propstat>
      <d:prop>
        <d:current-user-principal><d:href>/principals/joe/</d:href></d:current-user-principal>
        <c:calendar-home-set>
          <d:href>/calendars/joe/</d:href>
        </c:calendar-home-set>
        <c:calendar-user-address-set>
          <d:href>mailto:joe@example.com</d:href>
          <d:href>/principals/joe/</d:href>
        </c:calendar-user-address-set>
        <d:displayname><![CDATA[Joe <home>]]></d:displayname>
        <d:unknown>&undeclared;</d:unknown>
      </d:prop>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/calendars/joe/work/</d:href>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0].href, "/principals/joe/");
        assert_eq!(
            responses[0].current_user_principal.as_deref(),
            Some("/principals/joe/")
        );
        assert_eq!(
            responses[0].calendar_home_set.as_deref(),
            Some("/calendars/joe/")
        );
        assert_eq!(
            responses[0].calendar_user_addresses,
            ["mailto:joe@example.com", "/principals/joe/"]
        );
        assert_eq!(responses[0].displayname.as_deref(), Some("Joe <home>"));
        assert_eq!(responses[1].href, "/calendars/joe/work/");
        assert!(!responses[1].resource_type_calendar);
    }

    #[test]
    fn a_broken_document_gives_what_was_read_before_the_break() {
        let xml = r#"<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/one/</d:href></d:response>
  <d:response><d:href>/two/</d:href></d:wrong>"#;
        let responses = parse_multistatus(xml);
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].href, "/one/");
        assert!(parse_calendar_query(xml).is_empty());
    }

    #[test]
    fn calendar_data_with_references_and_cdata_stays_whole() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/calendars/joe/personal/one.ics</d:href>
    <d:propstat><d:prop>
      <d:getetag>"e1"</d:getetag>
      <c:calendar-data>BEGIN:VCALENDAR&#13;
SUMMARY:Plan &amp; review&#13;
END:VCALENDAR</c:calendar-data>
    </d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/calendars/joe/personal/two.ics</d:href>
    <d:propstat><d:prop>
      <c:calendar-data><![CDATA[BEGIN:VCALENDAR
SUMMARY:A & B
END:VCALENDAR]]></c:calendar-data>
    </d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;
        let items = parse_calendar_query(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].0, "/calendars/joe/personal/one.ics");
        assert_eq!(
            items[0].2,
            "BEGIN:VCALENDAR\r\nSUMMARY:Plan & review\r\nEND:VCALENDAR"
        );
        assert_eq!(items[1].1, None);
        assert_eq!(items[1].2, "BEGIN:VCALENDAR\nSUMMARY:A & B\nEND:VCALENDAR");
    }
}
