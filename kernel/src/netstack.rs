//! Bounded IPv4 client and one local TCP service. No raw user access.
//! Default deny: only DHCP, solicited ICMP/DNS and a single explicit
//! TCP service on the isolated QEMU host gateway. No forwarding.
use crate::debug;
const LOCAL:[u8;4]=[10,0,2,15];
const GW:[u8;4]=[10,0,2,2];
const DNS:[u8;4]=[10,0,2,3];
const ZERO:[u8;4]=[0;4];
const BCAST:[u8;4]=[255;4];
const BMAC:[u8;6]=[255;6];
const PORT:u16=8080;
const DNS_PORT:u16=53001;
const DNS_Q:&[u8]=b"\x07example\x03com\x00\x00\x01\x00\x01";
const RESPONSE:&[u8]=b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\nAETHER OS\n";
const MAX_FRAME:usize=1514;
const SOCK_BYTES:usize=256;
const HOST_UDP:u16=18081;
const SOCKS:usize=crate::scheduler::MAX;
#[derive(Clone,Copy)]
struct Socket{pid:u64,port:u16,waiting:bool,deadline:u64,len:usize,ready:bool,data:[u8;SOCK_BYTES]}
impl Socket{const EMPTY:Self=Self{pid:0,port:0,waiting:false,deadline:0,len:0,ready:false,data:[0;SOCK_BYTES]};}
pub(crate) struct Packet{data:[u8;MAX_FRAME],len:usize}
impl Packet{
    fn new()->Self{Self{data:[0;MAX_FRAME],len:60}}
    pub(crate) fn bytes(&self)->&[u8]{&self.data[..self.len]}
}
fn be16(b:&[u8],p:usize)->u16{u16::from_be_bytes([b[p],b[p+1]])}
fn be32(b:&[u8],p:usize)->u32{u32::from_be_bytes([b[p],b[p+1],b[p+2],b[p+3]])}
fn put16(b:&mut[u8],p:usize,v:u16){b[p..p+2].copy_from_slice(&v.to_be_bytes());}
fn put32(b:&mut[u8],p:usize,v:u32){b[p..p+4].copy_from_slice(&v.to_be_bytes());}
fn sum(mut s:u32,b:&[u8])->u32{
    let mut words=b.chunks_exact(2);
    for w in &mut words{s+=u32::from(u16::from_be_bytes([w[0],w[1]]));}
    if let Some(&v)=words.remainder().first(){s+=u32::from(v)<<8;}
    s
}
fn finish(mut s:u32)->u16{while s>>16!=0{s=(s&0xffff)+(s>>16);}!(s as u16)}
fn checksum(b:&[u8])->u16{finish(sum(0,b))}
fn transport(src:[u8;4],dst:[u8;4],protocol:u8,b:&[u8])->u16{
    finish(sum(sum(sum(u32::from(protocol)+b.len()as u32,&src),&dst),b))
}
fn ip(mac:[u8;6],next:[u8;6],src:[u8;4],dst:[u8;4],protocol:u8,payload:&[u8])->Packet{
    assert!(payload.len()<=1480);
    let mut p=Packet::new();
    p.data[..6].copy_from_slice(&next);p.data[6..12].copy_from_slice(&mac);
    put16(&mut p.data,12,0x0800);
    let b=&mut p.data[14..34];b[0]=0x45;put16(b,2,(20+payload.len())as u16);
    put16(b,6,0x4000);b[8]=64;b[9]=protocol;
    b[12..16].copy_from_slice(&src);b[16..20].copy_from_slice(&dst);
    let c=checksum(b);put16(b,10,c);
    p.data[34..34+payload.len()].copy_from_slice(payload);
    p.len=(34+payload.len()).max(60);p
}
fn udp(mac:[u8;6],next:[u8;6],src:[u8;4],dst:[u8;4],sport:u16,dport:u16,data:&[u8])->Packet{
    let mut b=[0u8;1480];let n=8+data.len();assert!(n<=b.len());
    put16(&mut b,0,sport);put16(&mut b,2,dport);put16(&mut b,4,n as u16);
    b[8..n].copy_from_slice(data);
    let c=transport(src,dst,17,&b[..n]);put16(&mut b,6,if c==0{0xffff}else{c});
    ip(mac,next,src,dst,17,&b[..n])
}
fn seed()->u32{
    let lo:u32;let hi:u32;
    unsafe{core::arch::asm!("rdtsc",out("eax")lo,out("edx")hi,options(nomem,nostack,preserves_flags));}
    (lo^hi.rotate_left(11)^0xa37e_0605).max(1)
}
fn due(now:u64,deadline:u64)->bool{now.wrapping_sub(deadline)<1u64<<63}

#[derive(Clone,Copy,PartialEq,Eq)]
enum Lease{Discover,Request,Bound,Failed}
#[derive(Clone,Copy,PartialEq,Eq)]
enum TcpState{Closed,SynReceived,Established,FinWait,TimeWait}
struct Tcp{state:TcpState,port:u16,send:u32,recv:u32,deadline:u64,retries:u8,acked:bool,request:[u8;512],used:usize}
impl Tcp{const fn new()->Self{Self{state:TcpState::Closed,port:0,send:0,recv:0,deadline:0,retries:0,acked:false,request:[0;512],used:0}}}
pub(crate) struct Stack{
    mac:[u8;6],gw:Option<[u8;6]>,dns_mac:Option<[u8;6]>,
    lease:Lease,xid:u32,deadline:u64,tries:u8,lease_end:u64,
    icmp_id:u16,icmp_sent:bool,icmp_done:bool,icmp_deadline:u64,
    dns_id:u16,dns_sent:bool,dns_done:bool,dns_deadline:u64,dns_arp:u8,dns_tries:u8,dns_ok:bool,icmp_ok:bool,
    tcp:Tcp,pending:Option<Packet>,pending_socket:Option<usize>,sockets:[Socket;SOCKS],rate_epoch:u64,rate:u16,drops:u64,dns_drops:u8,
}
impl Stack{
    pub(crate) fn new(mac:[u8;6])->Self{
        let x=seed();
        Self{mac,gw:None,dns_mac:None,lease:Lease::Discover,xid:x,deadline:0,tries:0,lease_end:0,
            icmp_id:x as u16,icmp_sent:false,icmp_done:false,icmp_deadline:0,
            dns_id:(x>>16)as u16,dns_sent:false,dns_done:false,dns_deadline:0,dns_arp:0,dns_tries:0,dns_ok:false,icmp_ok:false,
            tcp:Tcp::new(),pending:None,pending_socket:None,sockets:[Socket::EMPTY;SOCKS],rate_epoch:0,rate:0,drops:0,dns_drops:0}
    }
    pub(crate) fn gateway(&mut self,mac:[u8;6]){self.gw=Some(mac);}
    /// 1 = link, 2 = gateway, 3 = DHCP, 4 = ICMP, 5 = positive external DNS.
    pub(crate) fn status(&self,now:u64)->u8{
        if self.lease==Lease::Bound&&!due(now,self.lease_end){
            if self.dns_ok {5} else if self.icmp_ok {4} else {3}
        }else if self.gw.is_some(){2}else{1}
    }
    pub(crate) fn lease_address(&self, now:u64)->Option<[u8;4]> {
        (self.lease==Lease::Bound&&!due(now,self.lease_end)).then_some(LOCAL)
    }
    pub(crate) fn gateway_confirmed(&self)->bool { self.gw.is_some() }
    pub(crate) fn dns_failed(&self)->bool{self.dns_done&&!self.dns_ok}
    fn deny(&mut self)->bool{
        self.drops=self.drops.saturating_add(1);
        if self.drops==1{debug::write(b"AETHER FIREWALL FIRST DROP\n");}
        false
    }
    fn rate_ok(&mut self,now:u64)->bool{
        if now.wrapping_sub(self.rate_epoch)>=100{self.rate_epoch=now;self.rate=0;}
        if self.rate>=64{return false;}self.rate+=1;true
    }
    fn arp(&self,dst:[u8;4],target:[u8;6],reply:bool)->Packet{
        let mut p=Packet::new();
        p.data[..6].copy_from_slice(&target);p.data[6..12].copy_from_slice(&self.mac);
        p.data[12..22].copy_from_slice(&[8,6,0,1,8,0,6,4,0,if reply{2}else{1}]);
        p.data[22..28].copy_from_slice(&self.mac);p.data[28..32].copy_from_slice(&LOCAL);
        if reply{p.data[32..38].copy_from_slice(&target);}
        p.data[38..42].copy_from_slice(&dst);p
    }
    fn dhcp(&self)->Packet{
        let mut b=[0u8;300];b[0]=1;b[1]=1;b[2]=6;put32(&mut b,4,self.xid);
        put16(&mut b,10,0x8000);b[28..34].copy_from_slice(&self.mac);
        b[236..240].copy_from_slice(&[99,130,83,99]);
        let mut at=240;
        let ty=if self.lease==Lease::Discover{1}else{3};
        b[at..at+3].copy_from_slice(&[53,1,ty]);at+=3;
        if ty==3{
            b[at..at+6].copy_from_slice(&[50,4,10,0,2,15]);at+=6;
            b[at..at+6].copy_from_slice(&[54,4,10,0,2,2]);at+=6;
        }
        b[at..at+6].copy_from_slice(&[55,4,1,3,6,51]);at+=6;b[at]=255;
        udp(self.mac,BMAC,ZERO,BCAST,68,67,&b)
    }
    fn dhcp_receive(&mut self,b:&[u8],now:u64)->bool{
        if b.len()<240||b[0]!=2||b[1]!=1||b[2]!=6||be32(b,4)!=self.xid||
            b[16..20]!=LOCAL||b[28..34]!=self.mac||b[236..240]!=[99,130,83,99]{return self.deny();}
        let mut at=240;let mut ty=None;let mut server=None;let mut lease=None;let mut end=false;
        while at<b.len(){
            let k=b[at];at+=1;if k==0{continue;}if k==255{end=true;break;}
            if at==b.len(){return self.deny();}let len=b[at]as usize;at+=1;
            if len>b.len()-at{return self.deny();}
            let v=&b[at..at+len];at+=len;
            match k{
                53 if len==1&&ty.is_none()=>ty=Some(v[0]),
                54 if len==4&&server.is_none()=>server=Some([v[0],v[1],v[2],v[3]]),
                51 if len==4&&lease.is_none()=>lease=Some(be32(v,0)),
                53|54|51=>return self.deny(),
                _=>{}
            }
        }
        if !end||server!=Some(GW){return self.deny();}
        match (self.lease,ty){
            (Lease::Discover,Some(2)) if self.tries>0=>{
                self.lease=Lease::Request;self.tries=0;self.deadline=now;
                debug::write(b"AETHER DHCP OFFER ACCEPTED\n");true
            }
            (Lease::Request,Some(5)) if self.tries>0=>{
                let Some(seconds)=lease else{return self.deny();};
                if seconds==0{return self.deny();}
                self.lease=Lease::Bound;self.lease_end=now.wrapping_add(u64::from(seconds)*100);
                debug::write(b"AETHER DHCP LEASE PASS 10.0.2.15\n");true
            }
            _=>self.deny()
        }
    }
    fn tcp_packet(&self,seq:u32,ack:u32,flags:u8,data:&[u8])->Packet{
        let mut b=[0u8;512];let n=20+data.len();assert!(n<=b.len());
        put16(&mut b,0,PORT);put16(&mut b,2,self.tcp.port);
        put32(&mut b,4,seq);put32(&mut b,8,ack);b[12]=0x50;b[13]=flags;
        put16(&mut b,14,512);b[20..n].copy_from_slice(data);
        let c=transport(LOCAL,GW,6,&b[..n]);put16(&mut b,16,c);
        ip(self.mac,self.gw.unwrap(),LOCAL,GW,6,&b[..n])
    }
    fn tcp_receive(&mut self,b:&[u8],now:u64)->bool{
        if b.len()<20||transport(GW,LOCAL,6,b)!=0||be16(b,2)!=PORT{return self.deny();}
        let h=usize::from(b[12]>>4)*4;
        if h<20||h>b.len()||b[12]&15!=0||b[13]&0xe0!=0{return self.deny();}
        let port=be16(b,0);let seq=be32(b,4);let ack=be32(b,8);let flags=b[13];let data=&b[h..];
        if port<1024||self.pending.is_some(){return self.deny();}
        if self.tcp.state==TcpState::Closed{
            if flags!=2||!data.is_empty()||be16(b,14)<RESPONSE.len() as u16+1{return self.deny();}
            self.tcp=Tcp::new();self.tcp.state=TcpState::SynReceived;self.tcp.port=port;
            self.tcp.send=seed();self.tcp.recv=seq.wrapping_add(1);self.tcp.deadline=now.wrapping_add(100);
            self.pending=Some(self.tcp_packet(self.tcp.send,self.tcp.recv,0x12,&[]));
            return true;
        }
        if port!=self.tcp.port{return self.deny();}
        if flags&4!=0{
            if seq==self.tcp.recv{self.tcp=Tcp::new();return true;}
            return self.deny();
        }
        match self.tcp.state{
            TcpState::SynReceived=>{
                if flags==2&&seq.wrapping_add(1)==self.tcp.recv&&data.is_empty(){
                    self.pending=Some(self.tcp_packet(self.tcp.send,self.tcp.recv,0x12,&[]));return true;
                }
                if flags!=0x10&&flags!=0x18||ack!=self.tcp.send.wrapping_add(1)||seq!=self.tcp.recv{return self.deny();}
                self.tcp.send=ack;self.tcp.state=TcpState::Established;self.tcp.deadline=now.wrapping_add(1000);
                debug::write(b"AETHER TCP HANDSHAKE PASS\n");
                if data.is_empty(){return true;}
            }
            TcpState::Established=>{}
            TcpState::FinWait=>{
                let end=self.tcp.send.wrapping_add(RESPONSE.len()as u32+1);
                if seq!=self.tcp.recv||ack!=end||!data.is_empty()||!matches!(flags,0x10|0x11){return self.deny();}
                if flags&1!=0{
                    self.tcp.recv=self.tcp.recv.wrapping_add(1);
                    self.pending=Some(self.tcp_packet(end,self.tcp.recv,0x10,&[]));
                    self.tcp.state=TcpState::TimeWait;self.tcp.deadline=now.wrapping_add(200);
                }else if !self.tcp.acked{self.tcp.deadline=now.wrapping_add(1000);}
                if !self.tcp.acked{self.tcp.acked=true;debug::write(b"AETHER TCP RESPONSE ACK PASS\n");}
                return true;
            }
            TcpState::TimeWait=>{
                if flags==0x11&&seq.wrapping_add(1)==self.tcp.recv&&data.is_empty(){
                    let end=self.tcp.send.wrapping_add(RESPONSE.len()as u32+1);
                    if ack!=end{return self.deny();}
                    self.pending=Some(self.tcp_packet(end,self.tcp.recv,0x10,&[]));return true;
                }
                return self.deny();
            }
            TcpState::Closed=>return self.deny(),
        }
        if seq!=self.tcp.recv||ack!=self.tcp.send||!matches!(flags,0x10|0x18){return self.deny();}
        if data.is_empty(){return true;}
        if data.len()>self.tcp.request.len()-self.tcp.used{self.tcp=Tcp::new();return self.deny();}
        self.tcp.request[self.tcp.used..self.tcp.used+data.len()].copy_from_slice(data);
        self.tcp.used+=data.len();self.tcp.recv=self.tcp.recv.wrapping_add(data.len()as u32);
        let request=&self.tcp.request[..self.tcp.used];
        if request.windows(4).any(|w|w==b"\r\n\r\n"){
            if !request.starts_with(b"GET / HTTP/1.")||be16(b,14)<RESPONSE.len() as u16+1{self.tcp=Tcp::new();return self.deny();}
            self.pending=Some(self.tcp_packet(self.tcp.send,self.tcp.recv,0x19,RESPONSE));
            self.tcp.state=TcpState::FinWait;self.tcp.retries=0;self.tcp.deadline=now.wrapping_add(100);
        }else{
            self.pending=Some(self.tcp_packet(self.tcp.send,self.tcp.recv,0x10,&[]));
        }
        true
    }
    fn dns_deny(&mut self,reason:&[u8])->bool{
        if self.dns_drops<8{self.dns_drops+=1;debug::write(b"AETHER DNS DROP: ");debug::write(reason);debug::write(b"\n");}self.deny()
    }
    fn dns_receive(&mut self,b:&[u8])->bool{
        if !self.dns_sent||self.dns_done||b.len()<12+DNS_Q.len()||be16(b,0)!=self.dns_id||
            be16(b,2)&0xfa00!=0x8000||be16(b,4)!=1||!b[12..12+DNS_Q.len()].eq_ignore_ascii_case(DNS_Q){return self.dns_deny(b"HEADER OR QUESTION");}
        // Require a structurally valid response and an A answer to the fixed
        // diagnostic name. DNS is not authenticated; this is not a TLS probe.
        let rcode=be16(b,2)&15;
        let mut at=12+DNS_Q.len();let count=u32::from(be16(b,6))+u32::from(be16(b,8))+u32::from(be16(b,10));
        if count>64{return self.deny();}
        let answers=u32::from(be16(b,6));let mut has_a=false;
        for index in 0..count{
            let owner=at;
            // Skip a wire-format name, validating label bounds and backward
            // compression pointers. No recursive decompression or allocation.
            loop{
                if at>=b.len(){return self.deny();}
                let len=b[at]as usize;
                if len==0{at+=1;break;}
                if len&0xc0==0xc0{
                    if at+1>=b.len(){return self.deny();}
                    let off=((len&63)<<8)|b[at+1]as usize;
                    if off<12||off>=at{return self.deny();}at+=2;break;
                }
                if len>63||at+1+len>b.len(){return self.deny();}at+=1+len;
            }
            if at+10>b.len(){return self.deny();}
            let kind=be16(b,at);let class=be16(b,at+2);let len=be16(b,at+8)as usize;at+=10;
            if len>b.len()-at{return self.deny();}
            let question_name=&DNS_Q[..DNS_Q.len()-4];
            let same=b.get(owner..owner+2)==Some(&[0xc0,0x0c])||b.get(owner..owner+question_name.len()).is_some_and(|v|v.eq_ignore_ascii_case(question_name));
            if index<answers&&same&&kind==1&&class==1&&len==4&&b[at..at+4]!=[0;4]{has_a=true;}
            at+=len;
        }
        if at!=b.len(){return self.dns_deny(b"RECORD LENGTH");}
        self.dns_done=true;self.dns_ok=rcode==0&&has_a;
        debug::write(b"AETHER DNS RESPONSE PASS\n");
        if self.dns_ok{debug::write(b"AETHER EXTERNAL DNS A ANSWER PASS\n");}
        else{debug::write(b"AETHER DNS RESPONSE NO A ANSWER\n");}
        true
    }
    pub(crate) fn receive(&mut self,f:&[u8],now:u64)->bool{
        if !self.rate_ok(now)||f.len()<42||f[6]&1!=0||f[6..12]==[0;6]||
            (f[..6]!=self.mac&&f[..6]!=BMAC){return self.deny();}
        let mut from=[0;6];from.copy_from_slice(&f[6..12]);
        if be16(f,12)==0x0806{
            if f[14..20]!=[0,1,8,0,6,4]||f[22..28]!=from||f[38..42]!=LOCAL{return self.deny();}
            if be16(f,20)==1&&f[28..32]==GW&&self.gw==Some(from)&&self.pending.is_none(){
                self.pending=Some(self.arp(GW,from,true));return true;
            }
            if be16(f,20)==1&&self.lease==Lease::Bound&&f[28..32]==DNS&&self.dns_mac==Some(from)&&self.pending.is_none(){
                self.pending=Some(self.arp(DNS,from,true));return true;
            }
            if be16(f,20)==2&&self.lease==Lease::Bound&&self.dns_arp>0&&!self.dns_sent&&
                f[28..32]==DNS&&f[32..38]==self.mac{
                self.dns_mac=Some(from);return true;
            }
            return self.deny();
        }
        if be16(f,12)!=0x0800{return self.deny();}
        let b=&f[14..];
        if b[0]!=0x45||b[8]==0||be16(b,6)&0xbfff!=0||checksum(&b[..20])!=0{return self.deny();}
        let total=be16(b,2)as usize;if total<20||total>b.len(){return self.deny();}
        let src=[b[12],b[13],b[14],b[15]];let dst=[b[16],b[17],b[18],b[19]];
        let protocol=b[9];let data=&b[20..total];
        if protocol==17{
            if data.len()<8||be16(data,4)as usize!=data.len()||
                (be16(data,6)!=0&&transport(src,dst,17,data)!=0){
                if src==DNS{return self.dns_deny(b"UDP LENGTH OR CHECKSUM");}return self.deny();
            }
            let sport=be16(data,0);let dport=be16(data,2);
            if self.lease!=Lease::Bound&&self.lease!=Lease::Failed&&src==GW&&
                self.gw==Some(from)&&(dst==LOCAL||dst==BCAST)&&sport==67&&dport==68{
                return self.dhcp_receive(&data[8..],now);
            }
            if src==DNS&&sport==53&&dport==DNS_PORT{
                if self.lease!=Lease::Bound||due(now,self.lease_end)||dst!=LOCAL||f[..6]!=self.mac||
                    (self.dns_mac!=Some(from)&&self.gw!=Some(from)){return self.dns_deny(b"ENDPOINT");}
                if due(now,self.dns_deadline){return self.dns_deny(b"DEADLINE");}
                return self.dns_receive(&data[8..]);
            }
            if self.lease==Lease::Bound&&!due(now,self.lease_end)&&src==GW&&dst==LOCAL&&
                self.gw==Some(from)&&f[..6]==self.mac&&sport==HOST_UDP{
                let Some(i)=self.sockets.iter().position(|s|s.pid!=0&&s.port==dport)else{return self.deny();};
                let sock=&mut self.sockets[i];let payload=&data[8..];
                if !sock.waiting||due(now,sock.deadline)||sock.ready||payload.len()>SOCK_BYTES{return self.deny();}
                sock.data[..payload.len()].copy_from_slice(payload);sock.len=payload.len();sock.ready=true;sock.waiting=false;
                debug::write(b"AETHER UDP SOCKET RX PASS\n");return true;
            }
            return self.deny();
        }
        if self.lease!=Lease::Bound||due(now,self.lease_end)||src!=GW||dst!=LOCAL||self.gw!=Some(from)||f[..6]!=self.mac{return self.deny();}
        match protocol{
            1 if self.icmp_sent&&!self.icmp_done&&!due(now,self.icmp_deadline)&&data.len()==16&&
                data[0]==0&&data[1]==0&&checksum(data)==0&&be16(data,4)==self.icmp_id&&
                be16(data,6)==1&&&data[8..]==b"AETHER06"=>{
                self.icmp_done=true;self.icmp_ok=true;debug::write(b"AETHER IPV4 ICMP ECHO PASS\n");true
            }
            6=>self.tcp_receive(data,now),
            _=>self.deny()
        }
    }
    pub(crate) fn poll(&mut self,now:u64)->Option<Packet>{
        let gw=self.gw?;
        if self.lease==Lease::Bound&&due(now,self.lease_end){
            *self=Self::new(self.mac);self.gw=Some(gw);
            debug::write(b"AETHER DHCP LEASE EXPIRED NETWORK CLOSED\n");
        }
        if let Some(p)=self.pending.take(){self.pending_socket=None;return Some(p);}
        if matches!(self.lease,Lease::Discover|Lease::Request)&&due(now,self.deadline){
            if self.tries>=4{self.lease=Lease::Failed;debug::write(b"AETHER DHCP UNAVAILABLE TIMEOUT\n");}
            else{self.tries+=1;self.deadline=now.wrapping_add(150);return Some(self.dhcp());}
        }
        if self.lease!=Lease::Bound{return None;}
        if !self.icmp_sent{
            self.icmp_sent=true;self.icmp_deadline=now.wrapping_add(300);
            let mut b=[0u8;16];b[0]=8;put16(&mut b,4,self.icmp_id);put16(&mut b,6,1);
            b[8..].copy_from_slice(b"AETHER06");let c=checksum(&b);put16(&mut b,2,c);
            return Some(ip(self.mac,gw,LOCAL,GW,1,&b));
        }
        if self.icmp_sent&&!self.icmp_done&&due(now,self.icmp_deadline){
            self.icmp_done=true;debug::write(b"AETHER ICMP UNAVAILABLE TIMEOUT\n");
        }
        if self.dns_sent&&!self.dns_done&&due(now,self.dns_deadline){
            if self.dns_tries>=3{self.dns_done=true;debug::write(b"AETHER DNS UNAVAILABLE TIMEOUT\n");}
            else{self.dns_sent=false;self.dns_id=self.dns_id.wrapping_add(1);}
        }
        if !self.dns_sent&&!self.dns_done{
            if let Some(mac)=self.dns_mac{
                let mut b=[0u8;12+DNS_Q.len()];put16(&mut b,0,self.dns_id);
                put16(&mut b,2,0x0100);put16(&mut b,4,1);b[12..].copy_from_slice(DNS_Q);
                self.dns_sent=true;self.dns_tries+=1;self.dns_deadline=now.wrapping_add(500);
                debug::write(b"AETHER DNS QUERY EXAMPLE.COM\n");
                return Some(udp(self.mac,mac,LOCAL,DNS,DNS_PORT,53,&b));
            }
            if self.dns_arp==0||due(now,self.dns_deadline){
                if self.dns_arp>=3{self.dns_done=true;debug::write(b"AETHER DNS ARP UNAVAILABLE\n");}
                else{self.dns_arp+=1;self.dns_deadline=now.wrapping_add(100);return Some(self.arp(DNS,BMAC,false));}
            }
        }
        if self.tcp.state!=TcpState::Closed&&due(now,self.tcp.deadline){
            if self.tcp.retries>=3||self.tcp.acked||matches!(self.tcp.state,TcpState::Established|TcpState::TimeWait){
                self.tcp=Tcp::new();
            }else{
                self.tcp.retries+=1;self.tcp.deadline=now.wrapping_add(100);
                return Some(if self.tcp.state==TcpState::SynReceived{
                    self.tcp_packet(self.tcp.send,self.tcp.recv,0x12,&[])
                }else{self.tcp_packet(self.tcp.send,self.tcp.recv,0x19,RESPONSE)});
            }
        }
        None
    }
}


impl Stack{
    fn connected(&self,now:u64)->bool{self.lease==Lease::Bound&&!due(now,self.lease_end)&&self.gw.is_some()}
    pub(crate) fn socket_close(&mut self,id:usize){
        if self.pending_socket==Some(id){self.pending=None;self.pending_socket=None;}
        self.sockets[id]=Socket::EMPTY;
    }
    /// One connected datagram endpoint per app, fixed local lab peer.
    /// No arbitrary destination, raw packets, or unauthenticated remote service.
    pub(crate) fn socket_call(&mut self,id:usize,op:u64,a:[u64;6],now:u64)->u64{
        let result=self.socket_op(id,op,a,now);
        result.unwrap_or_else(|e|e as u64)
    }
    fn socket_op(&mut self,id:usize,op:u64,a:[u64;6],now:u64)->Result<u64,i64>{
        let pid=crate::scheduler::user_pid(id);
        if id==0||pid==0{return Err(-13);}
        if op==28{
            if a[0]!=17||a[1]!=u64::from(HOST_UDP){return Err(-13);}
            if !self.connected(now){return Err(-100);}
            if self.sockets[id].pid!=0{return Err(-16);}
            let start=seed()%16000;
            let port=(0..16000).map(|k|49152+((start+k)%16000)as u16)
                .find(|&p|p!=DNS_PORT&&self.sockets.iter().all(|s|s.pid==0||s.port!=p)).ok_or(-24i64)?;
            self.sockets[id]=Socket{pid,port,..Socket::EMPTY};
            debug::write(b"AETHER UDP SOCKET OPEN PASS\n");return Ok(1);
        }
        if a[0]!=1||self.sockets[id].pid!=pid{return Err(-9);}
        if op==31{self.socket_close(id);return Ok(0);}
        if !self.connected(now){return Err(-100);}
        let s=&mut self.sockets[id];
        match op{
            29=>{
                if a[2]==0||a[2]>SOCK_BYTES as u64{return Err(-90);}
                if s.waiting&&!due(now,s.deadline)||s.ready||self.pending.is_some(){return Err(-11);}
                let mut data=[0u8;SOCK_BYTES];let n=a[2]as usize;
                if !crate::usercopy::read(a[1],&mut data[..n]){return Err(-14);}
                self.pending=Some(udp(self.mac,self.gw.unwrap(),LOCAL,GW,s.port,HOST_UDP,&data[..n]));
                self.pending_socket=Some(id);s.waiting=true;s.deadline=now.wrapping_add(500);
                debug::write(b"AETHER UDP SOCKET TX QUEUED\n");Ok(n as u64)
            }
            30=>{
                if !s.ready{
                    if s.waiting&&due(now,s.deadline){s.waiting=false;return Err(-110);}
                    return Err(-11);
                }
                if a[2]<s.len as u64{return Err(-90);}
                if !crate::usercopy::write(a[1],&s.data[..s.len]){return Err(-14);}
                let n=s.len;s.data.fill(0);s.len=0;s.ready=false;Ok(n as u64)
            }
            _=>Err(-38),
        }
    }
}
