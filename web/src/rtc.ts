import { preferRtcCodec, type VideoCodec } from "./codec";

// Non-trickle SDP exchange. The API derives the stream from the authenticated lease.
export async function connectRtc(
  el: HTMLVideoElement,
  pc: RTCPeerConnection,
  negotiate: (sdp: string) => Promise<RTCSessionDescriptionInit>,
  signal: AbortSignal,
  preferredCodec?: VideoCodec,
) {
  const mediaStream = new MediaStream();
  const firstFrame = new Promise<void>((resolve, reject) => {
    el.addEventListener("playing", () => resolve(), { once: true, signal });
    signal.addEventListener("abort", () => reject(Error("协商终止")), {
      once: true,
    });
    pc.ontrack = (e) => {
      if (!signal.aborted) {
        mediaStream.addTrack(e.track);
        if (el.srcObject !== mediaStream) el.srcObject = mediaStream;
        void el
          .play()
          .catch(() => {
            el.muted = true;
            return el.play();
          })
          .catch(reject);
      }
    };
    pc.onconnectionstatechange = () => {
      if (pc.connectionState === "failed") reject(Error("WebRTC 连接失败"));
    };
  });
  const offer = async () => {
    const videoTx = pc.addTransceiver("video", { direction: "recvonly" });
    preferRtcCodec(videoTx, preferredCodec);
    pc.addTransceiver("audio", { direction: "recvonly" });
    await pc.setLocalDescription(await pc.createOffer());
    if (pc.iceGatheringState !== "complete") {
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, 1500);
        pc.onicegatheringstatechange = () => {
          if (pc.iceGatheringState === "complete") {
            clearTimeout(timer);
            resolve();
          }
        };
      });
    }
    signal.throwIfAborted();
    const answer = await negotiate(pc.localDescription!.sdp);
    signal.throwIfAborted();
    await pc.setRemoteDescription(answer);
  };
  await Promise.all([offer(), firstFrame]);
}
