use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

const MAX: usize = 256 * 1024;
enum Event {
    Packet(Peer, Vec<u8>),
    Closed(Peer),
}

// A frame is complete only when all declared body bytes are present.
fn frame_len(bytes: &[u8]) -> Result<Option<usize>, ()> {
    let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
        return if bytes.len() > 16384 {
            Err(())
        } else {
            Ok(None)
        };
    };
    if end > 16384 {
        return Err(());
    }
    let head = std::str::from_utf8(&bytes[..end]).map_err(|_| ())?;
    let mut lengths = head
        .split("\r\n")
        .filter_map(|s| s.split_once(':'))
        .filter(|(k, _)| {
            k.trim().eq_ignore_ascii_case("Content-Length") || k.trim().eq_ignore_ascii_case("l")
        });
    let size = lengths
        .next()
        .ok_or(())?
        .1
        .trim()
        .parse::<usize>()
        .map_err(|_| ())?;
    if size > MAX || lengths.next().is_some() {
        return Err(());
    }
    let len = end + 4 + size;
    Ok((bytes.len() >= len).then_some(len))
}
async fn connection(
    mut stream: TcpStream,
    peer: Peer,
    events: mpsc::Sender<Event>,
    mut output: mpsc::Receiver<String>,
) {
    let mut buf = Vec::with_capacity(4096);
    let mut data = [0u8; 8192];
    'read: loop {
        tokio::select! {
            packet=output.recv()=>{
                let Some(packet)=packet else{break};
                if !matches!(timeout(Duration::from_secs(5),stream.write_all(packet.as_bytes())).await,Ok(Ok(()))){break}
            }
            read=timeout(Duration::from_secs(200),stream.read(&mut data))=>{
                let Ok(Ok(n))=read else{break};
                if n==0{break}
                buf.extend_from_slice(&data[..n]);
                loop{
                    while buf.starts_with(b"\r\n"){buf.drain(..2);}
                    match frame_len(&buf){
                        Ok(None)=>break,
                        Err(())=>break 'read,
                        Ok(Some(len))=>{
                            let packet=buf.drain(..len).collect();
                            if events.send(Event::Packet(peer,packet)).await.is_err(){return}
                        }
                    }
                }
            }
        }
    }
    let _ = events.send(Event::Closed(peer)).await;
}
async fn send(
    socket: &UdpSocket,
    outputs: &HashMap<Peer, mpsc::Sender<String>>,
    presence: &Shared,
    peer: Peer,
    packet: String,
) {
    {
        let mut state = presence.write().await;
        if let Some(dev) = state.device_for_peer(peer, &packet) {
            state.record_trace(
                &dev,
                "OUT",
                peer.protocol(),
                &peer.addr.to_string(),
                &packet,
            );
        }
    }
    if peer.connection.is_some() {
        if let Some(tx) = outputs.get(&peer) {
            let _ = tx.try_send(packet);
        }
    } else {
        let _ = socket.send_to(packet.as_bytes(), peer.addr).await;
    }
}
impl Registrar {
    pub(super) async fn run(mut self, socket: UdpSocket, tcp: Option<TcpListener>) {
        let mut buf = vec![0u8; 65536];
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (events, mut incoming) = mpsc::channel(128);
        let mut outputs = HashMap::new();
        let mut serial = 0u64;
        loop {
            let event = tokio::select! {
                _=tick.tick()=>{
                    for (peer,packet) in self.poll_catalogs().await{
                        send(&socket,&outputs,&self.presence,peer,packet).await;
                    }
                    continue
                }
                result=socket.recv_from(&mut buf)=>{
                    let Ok((n,addr))=result else{continue};
                    Event::Packet(Peer{addr,connection:None},buf[..n].to_vec())
                }
                result=async{tcp.as_ref().unwrap().accept().await},if tcp.is_some() && outputs.len()<1024=>{
                    let Ok((stream,addr))=result else{continue};
                    serial+=1;
                    let peer=Peer{addr,connection:Some(serial)};
                    let (tx,rx)=mpsc::channel(32);
                    outputs.insert(peer,tx);
                    tokio::spawn(connection(stream,peer,events.clone(),rx));
                    continue
                }
                Some((peer,packet))=self.outbox.recv()=>{send(&socket,&outputs,&self.presence,peer,packet).await;continue}
                Some(event)=incoming.recv()=>event
            };
            match event {
                Event::Packet(peer, packet) => {
                    let text = wvp_sip::decode_gb_or_utf8(&packet);
                    {
                        let mut state = self.presence.write().await;
                        if let Some(dev) = state.device_for_peer(peer, &text) {
                            state.record_trace(
                                &dev,
                                "IN",
                                peer.protocol(),
                                &peer.addr.to_string(),
                                &text,
                            );
                        }
                    }
                    let reply = if packet.starts_with(b"SIP/2.0 ") || packet.starts_with(b"BYE ") {
                        self.presence.read().await.route(peer, &packet)
                    } else {
                        self.process(&packet, peer).await
                    };
                    if let Some(reply) = reply {
                        send(&socket, &outputs, &self.presence, peer, reply).await;
                    }
                }
                Event::Closed(peer) => {
                    outputs.remove(&peer);
                    let mut state = self.presence.write().await;
                    for r in state
                        .devices
                        .values_mut()
                        .flatten()
                        .filter(|r| r.peer == peer)
                    {
                        r.expires = Instant::now();
                    }
                }
            }
        }
    }
}
#[test]
fn length_limits() {
    assert_eq!(
        frame_len(b"SIP/2.0 200 OK\r\nContent-Length: 3\r\n\r\na"),
        Ok(None)
    );
    assert!(frame_len(b"X\r\nContent-Length: 0\r\nl: 1\r\n\r\n").is_err());
    assert!(frame_len(b"X\r\nContent-Length: 262145\r\n\r\n").is_err());
}
