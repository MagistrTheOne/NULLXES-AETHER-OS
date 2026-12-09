//! Terminal-owned single-line clipboard. Optional explicit host bridge on
//! COM2; no unsolicited clipboard reads or command execution.
use crate::drivers::{inb,outb};
const PORT:u16=0x2f8;
const CAP:usize=192;
pub(crate) const COPY_CAP:usize=4096;
const TX_CAP:usize=2*COPY_CAP+32;
const RX_CAP:usize=2*CAP+24;
#[derive(Clone,Copy)]
pub(crate) struct Text{pub bytes:[u8;CAP],pub len:usize}
impl Text{
    const EMPTY:Self=Self{bytes:[0;CAP],len:0};
    fn from(src:&[u8])->Self{
        let mut v=Self::EMPTY;
        for &b in src{
            if b==b'\r'||b==b'\n'||v.len==CAP{break;}
            if (32..=126).contains(&b){v.bytes[v.len]=b;v.len+=1;}
        }v
    }
}
pub(crate) struct Clipboard{
    local:Text,online:bool,seq:u64,pending:Option<(u64,u64)>,
    tx:[u8;TX_CAP],tx_at:usize,tx_len:usize,rx:[u8;RX_CAP],rx_len:usize,discard:bool,
}
impl Clipboard{
    pub(crate) const fn new()->Self{
        Self{local:Text::EMPTY,online:false,seq:0,pending:None,
            tx:[0;TX_CAP],tx_at:0,tx_len:0,rx:[0;RX_CAP],rx_len:0,discard:false}
    }
    pub(crate) fn initialize(&mut self){
        outb(PORT+7,0x55);if inb(PORT+7)!=0x55{return;}
        outb(PORT+7,0xaa);if inb(PORT+7)!=0xaa{return;}
        outb(PORT+3,3);outb(PORT+1,0);outb(PORT+3,0x80);
        outb(PORT,1);outb(PORT+1,0);outb(PORT+3,3);
        outb(PORT+2,0xc7);outb(PORT+4,3);
        self.online=true;
        crate::debug::write(b"AETHER TERMINAL COM2 CLIPBOARD PORT READY\n");
    }
    fn enqueue(&mut self,frame:&[u8])->bool{
        if !self.online{return false;}
        if self.tx_at!=0{
            self.tx.copy_within(self.tx_at..self.tx_len,0);
            self.tx_len-=self.tx_at;self.tx_at=0;
        }
        if frame.len()>self.tx.len()-self.tx_len{return false;}
        self.tx[self.tx_len..self.tx_len+frame.len()].copy_from_slice(frame);
        self.tx_len+=frame.len();true
    }
    pub(crate) fn cancel(&mut self){self.pending=None;}
    // Host transmission is explicit. Local fallback remains a single
    // printable command line; multiline output is never executed as input.
    pub(crate) fn copy(&mut self,src:&[u8])->bool{
        self.cancel();
        if src.is_empty()||src.len()>COPY_CAP||src.iter().any(|&v|v!=b'\n'&&!(32..=126).contains(&v)){return false;}
        self.local=Text::from(src);
        if !self.online{return false;}
        if self.tx_at!=0{
            self.tx.copy_within(self.tx_at..self.tx_len,0);
            self.tx_len-=self.tx_at;self.tx_at=0;
        }
        let size=3+2*src.len();
        if size>self.tx.len()-self.tx_len{return false;}
        let start=self.tx_len;
        self.tx[start..start+2].copy_from_slice(b"C ");
        for (i,&v) in src.iter().enumerate(){self.tx[start+2+i*2]=hex(v>>4);self.tx[start+3+i*2]=hex(v&15);}
        self.tx[start+size-1]=b'\n';self.tx_len+=size;true
    }
    pub(crate) fn paste(&mut self,now:u64)->Option<Text>{
        self.cancel();
        if self.seq==u64::MAX{return Some(self.local);}
        self.seq+=1;
        let mut frame=[0u8;19];frame[..2].copy_from_slice(b"P ");
        for i in 0..16{frame[2+i]=hex(((self.seq>>(60-4*i))&15)as u8);}
        frame[18]=b'\n';
        if self.enqueue(&frame){self.pending=Some((self.seq,now.wrapping_add(100)));None}
        else{Some(self.local)}
    }
    fn reply(&mut self)->Option<Text>{
        let line=&self.rx[..self.rx_len];
        let (expected,_)=self.pending?;
        if line.len()<19||&line[..2]!=b"V "||line[18]!=b' '{return None;}
        let mut id=0u64;for &v in &line[2..18]{id=(id<<4)|u64::from(unhex(v)?);}
        if id!=expected{return None;}
        let data=&line[19..];if data.len()%2!=0||data.len()>CAP*2{return None;}
        let mut raw=[0u8;CAP];
        for (i,pair) in data.chunks_exact(2).enumerate(){raw[i]=(unhex(pair[0])?<<4)|unhex(pair[1])?;}
        self.pending=None;self.local=Text::from(&raw[..data.len()/2]);
        Some(self.local)
    }
    pub(crate) fn poll(&mut self,now:u64)->Option<Text>{
        let mut result=None;
        if self.online{
            for _ in 0..64{
                if self.tx_at==self.tx_len||inb(PORT+5)&0x20==0{break;}
                outb(PORT,self.tx[self.tx_at]);self.tx_at+=1;
            }
            if self.tx_at==self.tx_len{self.tx_at=0;self.tx_len=0;}
            for _ in 0..64{
                let status=inb(PORT+5);if status&1==0{break;}
                let b=inb(PORT);
                if status&0x1e!=0{self.discard=true;}
                if b==b'\n'{
                    if !self.discard{if let Some(v)=self.reply(){result=Some(v);}}
                    self.rx_len=0;self.discard=false;
                }else if !self.discard{
                    if self.rx_len==self.rx.len(){self.discard=true;}
                    else{self.rx[self.rx_len]=b;self.rx_len+=1;}
                }
            }
        }
        if let Some((_,deadline))=self.pending{
            if now.wrapping_sub(deadline)<1u64<<63{self.pending=None;result=Some(self.local);}
        }
        result
    }
}
fn hex(n:u8)->u8{b"0123456789abcdef"[n as usize]}
fn unhex(b:u8)->Option<u8>{
    match b{b'0'..=b'9'=>Some(b-b'0'),b'a'..=b'f'=>Some(b-b'a'+10),b'A'..=b'F'=>Some(b-b'A'+10),_=>None}
}
