"""Train a new bounded MoE decoder and export NXW2 base + NXM/NXE shards.
This is not a converter for the original KLAREN 20.9B checkpoint.
Requires the user's existing PyTorch. No installation or training in guest.
"""
import argparse
import math
import pathlib
import struct
import zlib
from pack_klaren import encode
from pack_klaren2 import learn_bpe, spec, pack, BASE, MAX_VOCAB

def train(a):
    import torch
    from torch import nn
    d,h,layers,ctx,heads=a.dim,a.hidden,a.layers,a.context,a.heads
    experts,k=a.experts,a.top_k
    spec(d,h,layers,ctx,heads,BASE)
    if not 2<=experts<=8 or not 1<=k<=min(2,experts):
        raise ValueError("expert count / top-k")
    raw=a.train_text.read_bytes()
    if not raw or len(raw)>1024*1024:
        raise ValueError("corpus size")
    raw.decode("utf-8")
    lines=[line for line in raw.splitlines() if line]
    if not lines:
        raise ValueError("empty corpus")
    pairs,seqs=learn_bpe(lines,a.vocab)
    vocab=BASE+len(pairs)
    torch.manual_seed(a.seed)
    torch.set_num_threads(2)
    hd=d//heads
    inv=10000.0**(-torch.arange(0,hd,2,dtype=torch.float32)/hd)
    theta=torch.arange(ctx,dtype=torch.float32)[:,None]*inv[None,:]
    rope=torch.stack((theta.cos(),theta.sin()),dim=-1).reshape(ctx,hd)
    def rotate(x):
        y=x.reshape(*x.shape[:-1],hd//2,2)
        t=rope[:x.shape[-2]].reshape(1,1,x.shape[-2],hd//2,2)
        u,v=y[...,0],y[...,1]
        c,s=t[...,0],t[...,1]
        return torch.stack((u*c-v*s,u*s+v*c),dim=-1).flatten(-2)
    def rms(x,w):
        return x*torch.rsqrt(x.square().mean(dim=-1,keepdim=True)+1e-5)*w

    class Expert(nn.Module):
        def __init__(self):
            super().__init__()
            self.gate=nn.Linear(d,h,bias=False)
            self.up=nn.Linear(d,h,bias=False)
            self.down=nn.Linear(h,d,bias=False)
        def forward(self,x):
            return self.down(nn.functional.silu(self.gate(x))*self.up(x))

    class Block(nn.Module):
        def __init__(self):
            super().__init__()
            self.norm1=nn.Parameter(torch.ones(d))
            self.norm2=nn.Parameter(torch.ones(d))
            self.q=nn.Linear(d,d,bias=False)
            self.k=nn.Linear(d,d,bias=False)
            self.v=nn.Linear(d,d,bias=False)
            self.o=nn.Linear(d,d,bias=False)
            self.router=nn.Linear(d,experts,bias=False)
            self.experts=nn.ModuleList(Expert() for _ in range(experts))
        def forward(self,x,valid):
            z=rms(x,self.norm1)
            def split(t):
                return t.reshape(t.shape[0],t.shape[1],heads,hd).transpose(1,2)
            q,kk,v=rotate(split(self.q(z))),rotate(split(self.k(z))),split(self.v(z))
            score=q@kk.transpose(-2,-1)/math.sqrt(hd)
            mask=torch.ones(x.shape[1],x.shape[1],dtype=torch.bool).triu(1)
            att=score.masked_fill(mask,float("-inf")).softmax(dim=-1)@v
            x=x+self.o(att.transpose(1,2).reshape_as(x))
            z=rms(x,self.norm2)
            logits=self.router(z)
            top,index=logits.topk(k,dim=-1)
            weights=torch.zeros_like(logits).scatter(-1,index,top.softmax(dim=-1))
            # Dense evaluation during tiny host training; only selected
            # experts receive nonzero mixture weight. Guest loads top-k.
            mixed=sum(e(z)*weights[...,i:i+1] for i,e in enumerate(self.experts))
            selected=nn.functional.one_hot(index,experts).float().sum(dim=-2)/k
            aux=experts*(logits.softmax(dim=-1)[valid].mean(dim=0)*selected[valid].mean(dim=0)).sum()
            return x+mixed,aux

    class Model(nn.Module):
        def __init__(self):
            super().__init__()
            self.embedding=nn.Embedding(vocab,d)
            self.blocks=nn.ModuleList(Block() for _ in range(layers))
            self.norm=nn.Parameter(torch.ones(d))
            self.head=nn.Linear(d,vocab,bias=False)
        def forward(self,t,valid):
            x=self.embedding(t);aux=0
            for b in self.blocks:
                x,v=b(x,valid);aux=aux+v
            return self.head(rms(x,self.norm)),aux/layers

    seqs=[[256,*seq,257] for seq in seqs]
    model=Model()
    optim=torch.optim.AdamW(model.parameters(),lr=0.003)
    print(f"NXMOE training | CPU | experts={experts} top-k={k} vocab={vocab}",flush=True)
    for step in range(a.steps):
        xs=[];ys=[]
        for idx in torch.randint(0,len(seqs),(8,)).tolist():
            seq=seqs[idx]
            start=int(torch.randint(0,max(1,len(seq)-ctx),(1,)).item())
            row=seq[start:start+ctx+1]
            x,y=row[:-1],row[1:]
            xs.append(x+[257]*(ctx-len(x)))
            ys.append(y+[-100]*(ctx-len(y)))
        x=torch.tensor(xs,dtype=torch.long)
        y=torch.tensor(ys,dtype=torch.long)
        logits,aux=model(x,y!=-100)
        ce=nn.functional.cross_entropy(logits.reshape(-1,vocab),y.reshape(-1),ignore_index=-100)
        loss=ce+0.01*aux
        optim.zero_grad(set_to_none=True)
        loss.backward()
        nn.utils.clip_grad_norm_(model.parameters(),1.0)
        optim.step()
        if step==0 or (step+1)%50==0 or step+1==a.steps:
            print(f"step {step+1}/{a.steps} CE={ce.item():.4f} balance={aux.item():.4f}",flush=True)

    def vals(t):
        return t.detach().cpu().contiguous().reshape(-1).tolist()

    # NXW2 base contains the shared attention/norm/head plus expert 0
    # compatibility tensors. The MoE runtime does not execute those FFNs.
    base={"embedding":vals(model.embedding.weight),"rope":vals(rope),
          "norm":vals(model.norm),"head":vals(model.head.weight)}
    routers=bytearray();crcs=[]
    a.output.mkdir(parents=True,exist_ok=True)
    dtype={"int8":2,"int4":3}[a.dtype]
    for l,b in enumerate(model.blocks):
        p=f"layer{l}."
        base[p+"norm1"]=vals(b.norm1)
        base[p+"norm2"]=vals(b.norm2)
        for name in ("q","k","v","o"):
            base[p+name]=vals(getattr(b,name).weight)
        for name in ("gate","up","down"):
            base[p+name]=vals(getattr(b.experts[0],name).weight)
        routers+=encode(vals(b.router.weight),a.dtype)
        for e,expert in enumerate(b.experts):
            payload=b"".join(encode(vals(getattr(expert,name).weight),a.dtype)
                             for name in ("gate","up","down"))
            crc=zlib.crc32(payload);crcs.append(crc)
            header=struct.pack("<8s6H3I",b"NXEX0001",d,h,l,e,dtype,0,len(payload),crc,0)
            path=a.output/f"E{l:02d}{e:02d}.NXE"
            path.write_bytes(header+payload)
            print(f"{path.name}: {len(header)+len(payload)} bytes CRC32 {crc:08x}")
    pack(a.output/"KLRMOE.NXW",(d,h,layers,ctx,heads),pairs,base,a.dtype)
    payload=routers+b"".join(struct.pack("<I",v) for v in crcs)
    header=struct.pack("<8s6H3I",b"NXMOE001",d,h,layers,experts,k,dtype,len(payload),zlib.crc32(payload),0)
    (a.output/"KLRMOE.NXM").write_bytes(header+payload)
    print(f"KLRMOE.NXM: {len(header)+len(payload)} bytes")
    print(f"MoE parameters: {sum(p.numel() for p in model.parameters())} | expert shards {len(crcs)} | top-k {k}")

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--train-text",type=pathlib.Path,required=True)
    p.add_argument("--output",type=pathlib.Path,required=True)
    p.add_argument("--dtype",choices=("int8","int4"),default="int4")
    p.add_argument("--dim",type=int,default=16)
    p.add_argument("--hidden",type=int,default=32)
    p.add_argument("--layers",type=int,default=1)
    p.add_argument("--context",type=int,default=32)
    p.add_argument("--heads",type=int,default=4)
    p.add_argument("--vocab",type=int,default=288)
    p.add_argument("--experts",type=int,default=4)
    p.add_argument("--top-k",type=int,default=2)
    p.add_argument("--steps",type=int,default=400)
    p.add_argument("--seed",type=int,default=42)
    a=p.parse_args()
    if not 1<=a.steps<=10000 or not BASE<=a.vocab<=MAX_VOCAB:
        raise ValueError("training arguments")
    train(a)

if __name__=="__main__":
    main()
