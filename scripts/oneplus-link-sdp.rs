// Included only in the isolated lab host built by build-oneplus-link.py.
fn shaped_sdp(sdp: &str, host: bool) -> String {
    let host_ip = std::env::var("RILL_LAB_HOST_IP").expect("missing test host IPv4 address");
    let phone_ip = std::env::var("RILL_LAB_PHONE_IP").expect("missing OnePlus Wi-Fi IPv4 address");
    let original = if host { &host_ip } else { &phone_ip };
    let mut port = None;
    let lines: Vec<_> = sdp
        .lines()
        .map(str::trim_end)
        .filter_map(|line| {
            if !line.starts_with("a=candidate:") {
                return Some(line.to_owned());
            }
            let mut fields: Vec<_> = line.split_ascii_whitespace().collect();
            if fields.len() < 8 || !fields[2].eq_ignore_ascii_case("udp") || fields[4] != original {
                return None;
            }
            let candidate = fields[5].parse::<u16>().ok()?;
            if *port.get_or_insert(candidate) != candidate {
                return None;
            }
            fields[4] = &host_ip;
            fields[5] = if host { "35991" } else { "35992" };
            Some(fields.join(" "))
        })
        .collect();
    if let Some(port) = port {
        let side = if host { "host" } else { "phone" };
        std::fs::write(format!(".rill-test/shaper-{side}-port"), port.to_string())
            .expect("could not publish test UDP port");
    }
    lines.join("\r\n") + "\r\n"
}
