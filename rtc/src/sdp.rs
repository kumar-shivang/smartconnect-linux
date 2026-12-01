//! Trimming the phone's offer before `webrtcbin` sees it.

/// Whether the offer has an H.264 payload type.
pub fn has_h264(sdp: &str) -> bool {
    sdp.lines().any(|l| l.starts_with("a=rtpmap:") && l.contains(" H264/90000"))
}

/// Keeps only the H.264 payload types of the video section and the RTX payload types that repair them
/// (`a=fmtp:<rtx> apt=<h264>`), and drops the `urn:3gpp:video-orientation` extension so the phone rotates
/// frames itself instead of tagging them. The phone lists H.265 first, which nothing here decodes; RTX
/// is what lets a lost packet be resent after a NACK. An offer without H.264 is returned as it is (check
/// [`has_h264`]). Attributes of other sections (audio, data) are left alone.
pub fn h264_only(sdp: &str) -> String {
    let lines: Vec<&str> = sdp.split("\r\n").flat_map(|l| l.split('\n')).filter(|l| !l.is_empty()).collect();
    let h264: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("a=rtpmap:"))
        .filter(|r| r.contains(" H264/90000"))
        .filter_map(|r| r.split(' ').next())
        .collect();
    if h264.is_empty() {
        return sdp.to_owned();
    }
    let rtx: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("a=fmtp:"))
        .filter_map(|r| {
            let (pt, params) = r.split_once(' ')?;
            let apt = params.split(';').find_map(|p| p.trim().strip_prefix("apt="))?;
            h264.contains(&apt).then_some(pt)
        })
        .collect();
    let kept: Vec<&str> = h264.iter().chain(rtx.iter()).copied().collect();
    fn pt_of(l: &str) -> Option<&str> {
        ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"].iter().find_map(|p| l.strip_prefix(p)).and_then(|r| r.split(' ').next())
    }
    let mut out = Vec::new();
    let mut in_video = false;
    for l in lines {
        if l.starts_with("m=") {
            in_video = l.starts_with("m=video");
        }
        if l.starts_with("a=extmap:") && l.contains("urn:3gpp:video-orientation") {
            continue;
        }
        if l.starts_with("m=video") {
            let parts: Vec<&str> = l.split(' ').collect();
            let keep: Vec<&str> = parts[3..].iter().copied().filter(|pt| kept.contains(pt)).collect();
            out.push(format!("{} {}", parts[..3].join(" "), keep.join(" ")));
        } else if in_video && let Some(pt) = pt_of(l) {
            if kept.contains(&pt) {
                out.push(l.to_owned());
            }
        } else {
            out.push(l.to_owned());
        }
    }
    out.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFER: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 98 102 103\r\na=mid:0\r\n\
a=extmap:3 urn:3gpp:video-orientation\r\n\
a=rtpmap:96 H265/90000\r\na=rtcp-fb:96 nack\r\n\
a=rtpmap:98 H264/90000\r\na=fmtp:98 profile-level-id=42e01f\r\na=rtcp-fb:98 nack pli\r\n\
a=rtpmap:102 rtx/90000\r\na=fmtp:102 apt=96\r\n\
a=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=98\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=rtpmap:111 opus/48000/2\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:2\r\n";

    #[test]
    fn keeps_h264_and_the_rtx_type_that_repairs_it_and_drops_orientation() {
        let out = h264_only(OFFER);
        assert!(out.contains("m=video 9 UDP/TLS/RTP/SAVPF 98 103\r\n"), "H.264 and its RTX type only: {out}");
        assert!(out.contains("a=rtpmap:98 H264/90000") && out.contains("a=fmtp:98 profile-level-id=42e01f") && out.contains("a=rtcp-fb:98 nack pli"));
        assert!(out.contains("a=rtpmap:103 rtx/90000") && out.contains("a=fmtp:103 apt=98"));
        assert!(!out.contains("H265") && !out.contains("video-orientation"));
        assert!(!out.contains("a=rtpmap:102") && !out.contains("apt=96"), "the RTX type of the dropped codec goes with it");
        assert!(out.contains("a=mid:0") && out.ends_with("\r\n"));
    }

    #[test]
    fn other_sections_are_left_alone() {
        let out = h264_only(OFFER);
        assert!(out.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111") && out.contains("a=rtpmap:111 opus/48000/2"), "audio is not touched: {out}");
        assert!(out.contains("m=application") && out.contains("a=mid:2"));
    }

    #[test]
    fn an_offer_without_h264_is_returned_unchanged() {
        let offer = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=rtpmap:96 VP8/90000\r\n";
        assert!(!has_h264(offer));
        assert_eq!(h264_only(offer), offer);
        assert!(has_h264(OFFER));
    }
}
