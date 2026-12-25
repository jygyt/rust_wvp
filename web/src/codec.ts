//! Browser H.264 / H.265 (HEVC) capability detection and WebRTC codec preference helpers.

export type VideoCodec = "H264" | "H265" | "";

export type BrowserCodecCaps = {
  mseH264: boolean;
  mseH265: boolean;
  rtcH264: boolean;
  rtcH265: boolean;
  nativeHls: boolean;
  nativeHlsH265: boolean;
};

let cachedCaps: BrowserCodecCaps | null = null;

export function normalizeCodec(raw?: string | null): VideoCodec {
  if (!raw) return "";
  const u = raw.trim().toUpperCase();
  if (
    u.includes("265") ||
    u.includes("HEVC") ||
    u.includes("HEV1") ||
    u.includes("HVC1")
  ) {
    return "H265";
  }
  if (u.includes("264") || u.includes("AVC")) {
    return "H264";
  }
  return "";
}

export function detectBrowserCodecs(): BrowserCodecCaps {
  if (cachedCaps) return cachedCaps;
  const ms =
    typeof MediaSource !== "undefined" &&
    typeof MediaSource.isTypeSupported === "function";
  const mseH264 = ms
    ? MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"') ||
      MediaSource.isTypeSupported('video/mp4; codecs="avc1.640028"')
    : false;
  const mseH265 = ms
    ? MediaSource.isTypeSupported('video/mp4; codecs="hev1.1.6.L93.B0"') ||
      MediaSource.isTypeSupported('video/mp4; codecs="hvc1.1.6.L93.B0"') ||
      MediaSource.isTypeSupported('video/mp4; codecs="hev1.2.4.L120.B0"') ||
      MediaSource.isTypeSupported('video/mp4; codecs="hvc1.1.6.L120.90"')
    : false;

  let rtcH264 = false;
  let rtcH265 = false;
  if (
    typeof RTCRtpReceiver !== "undefined" &&
    typeof RTCRtpReceiver.getCapabilities === "function"
  ) {
    const caps = RTCRtpReceiver.getCapabilities("video");
    const codecs = caps?.codecs ?? [];
    rtcH264 = codecs.some((c) => c.mimeType.toLowerCase() === "video/h264");
    rtcH265 = codecs.some(
      (c) =>
        c.mimeType.toLowerCase() === "video/h265" ||
        c.mimeType.toLowerCase() === "video/hevc",
    );
  }

  let nativeHls = false;
  let nativeHlsH265 = false;
  if (typeof document !== "undefined") {
    const v = document.createElement("video");
    nativeHls = Boolean(
      v.canPlayType("application/vnd.apple.mpegurl") ||
        v.canPlayType("application/x-mpegURL"),
    );
    nativeHlsH265 =
      nativeHls &&
      Boolean(
        v.canPlayType('application/vnd.apple.mpegurl; codecs="hvc1.1.6.L93.B0"') ||
          v.canPlayType('video/mp4; codecs="hvc1.1.6.L93.B0"'),
      );
  }

  cachedCaps = {
    mseH264,
    mseH265,
    rtcH264,
    rtcH265,
    nativeHls,
    nativeHlsH265,
  };
  return cachedCaps;
}

export function preferRtcCodec(
  transceiver: RTCRtpTransceiver,
  preferred?: VideoCodec,
) {
  if (
    !preferred ||
    typeof RTCRtpReceiver === "undefined" ||
    typeof RTCRtpReceiver.getCapabilities !== "function" ||
    typeof transceiver.setCodecPreferences !== "function"
  ) {
    return;
  }
  const caps = RTCRtpReceiver.getCapabilities("video");
  if (!caps?.codecs?.length) return;
  const targetMime = preferred === "H265" ? "video/h265" : "video/h264";
  const matched = caps.codecs.filter(
    (c) => c.mimeType.toLowerCase() === targetMime,
  );
  if (!matched.length) return;
  const rest = caps.codecs.filter(
    (c) => c.mimeType.toLowerCase() !== targetMime,
  );
  try {
    transceiver.setCodecPreferences([...matched, ...rest]);
  } catch {
    /* ignore browsers disallowing codec reordering */
  }
}
