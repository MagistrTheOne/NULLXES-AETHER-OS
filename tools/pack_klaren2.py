"""Train or pack the bounded NXKLR002 decoder used by KLAREN2.ELF.
No compatibility claim with the production KLAREN MoE.
Uses the existing pack_klaren quantizer; training requires installed torch.
"""
import argparse
import collections
import json
import math
import pathlib
import struct
import zlib
from pack_klaren import encode, flatten

BASE = 258
MAX_VOCAB = 512
ONE = 65536

def merge(seq, pair, token):
    out = []
    i = 0
    while i < len(seq):
        if i+1 < len(seq) and (seq[i],seq[i+1]) == pair:
            out.append(token)
            i += 2
        else:
            out.append(seq[i])
            i += 1
    return out

def validate_merges(pairs):
    if len(pairs) > MAX_VOCAB-BASE:
        raise ValueError("too many BPE merges")
    lengths = [1]*256+[0,0]
    seen = set()
    for a,b in pairs:
        if type(a) is not int or type(b) is not int or not (0 <= a < len(lengths) and 0 <= b < len(lengths)):
            raise ValueError("BPE forward reference")
        if not lengths[a] or not lengths[b] or lengths[a]+lengths[b] > 64 or (a,b) in seen:
            raise ValueError("invalid BPE merge")
        seen.add((a,b))
        lengths.append(lengths[a]+lengths[b])
    return lengths

def learn_bpe(lines, target):
    seqs = [list(line) for line in lines]
    lengths = [1]*256+[0,0]
    pairs = []
    seen = set()
    while BASE+len(pairs) < target:
        counts = collections.Counter()
        for seq in seqs:
            counts.update(zip(seq,seq[1:]))
        eligible = [(n,p) for p,n in counts.items()
                    if n >= 2 and p not in seen and lengths[p[0]]+lengths[p[1]] <= 64]
        if not eligible:
            break
        _,pair = min(eligible,key=lambda item:(-item[0],item[1]))
        token = BASE+len(pairs)
        pairs.append(pair)
        seen.add(pair)
        lengths.append(lengths[pair[0]]+lengths[pair[1]])
        seqs = [merge(seq,pair,token) for seq in seqs]
    return pairs,seqs

def spec(d,h,layers,ctx,heads,vocab):
    if not (4<=d<=128 and 4<=h<=256 and 1<=layers<=4 and 2<=ctx<=256 and
            1<=heads<=8 and d%heads==0 and (d//heads)%2==0 and BASE<=vocab<=MAX_VOCAB):
        raise ValueError("unsupported NXW2 shape")
    shapes = [("embedding",(vocab,d)),("rope",(ctx,d//heads))]
    for i in range(layers):
        p=f"layer{i}."
        shapes += [(p+"norm1",(d,)),(p+"q",(d,d)),(p+"k",(d,d)),(p+"v",(d,d)),
                   (p+"o",(d,d)),(p+"norm2",(d,)),(p+"gate",(h,d)),
                   (p+"up",(h,d)),(p+"down",(d,h))]
    return shapes+[("norm",(d,)),("head",(vocab,d))]

def encode_rope(values,dtype):
    if any(not math.isfinite(x) or abs(x)>1 for x in values):
        raise ValueError("RoPE value range")
    if dtype=="fp16":
        return encode(values,dtype)
    # Floor rather than ceil to keep decoded sine/cosine within [-1,1].
    maxq=127 if dtype=="int8" else 7
    scale=ONE//maxq
    q=[max(-maxq,min(maxq,round(v*ONE/scale))) for v in values]
    if dtype=="int8":
        data=bytes(v&255 for v in q)
    else:
        data=bytearray((len(q)+1)//2)
        for i,v in enumerate(q):
            data[i//2]|=(v&15)<<(4*(i%2))
    return struct.pack("<I",scale)+data

def pack(out,shape,pairs,weights,dtype):
    d,h,layers,ctx,heads=shape
    validate_merges(pairs)
    vocab=BASE+len(pairs)
    tensors=spec(*shape,vocab)
    if set(weights)!={name for name,_ in tensors}:
        raise ValueError("missing or unexpected tensor names")
    payload=bytearray()
    for a,b in pairs:
        payload+=struct.pack("<HH",a,b)
    params=0
    for name,dims in tensors:
        vals=list(flatten(weights[name]))
        if len(vals)!=math.prod(dims):
            raise ValueError(f"{name}: expected {dims}, got {len(vals)}")
        payload+=encode_rope(vals,dtype) if name=="rope" else encode(vals,dtype)
        if name!="rope":
            params+=len(vals)
    if len(payload)+32>2*1024*1024:
        raise ValueError("NXW2 exceeds 2 MiB limit")
    code={"fp16":1,"int8":2,"int4":3}[dtype]
    crc=zlib.crc32(payload)
    header=struct.pack("<8s6H3I",b"NXKLR002",d,h,layers,ctx,vocab,code,len(payload),crc,heads)
    out.parent.mkdir(parents=True,exist_ok=True)
    out.write_bytes(header+payload)
    print(f"NXW2: {out} | {dtype} | {len(header)+len(payload)} bytes | CRC32 {crc:08x}")
    print(f"Parameters {params} | vocab {vocab} | BPE merges {len(pairs)} | heads {heads}")

def train(path,shape,target,steps,seed):
    import torch
    from torch import nn
    d,h,layers,ctx,heads=shape
    spec(*shape,BASE)
    torch.manual_seed(seed)
    torch.set_num_threads(2)
    raw=path.read_bytes()
    if not raw or len(raw)>1024*1024:
        raise ValueError("training corpus size")
    raw.decode("utf-8")
    lines=[line for line in raw.splitlines() if line]
    if not lines:
        raise ValueError("empty corpus")
    pairs,seqs=learn_bpe(lines,target)
    vocab=BASE+len(pairs)
    hd=d//heads
    inv=10000.0**(-torch.arange(0,hd,2,dtype=torch.float32)/hd)
    theta=torch.arange(ctx,dtype=torch.float32)[:,None]*inv[None,:]
    rope=torch.stack((theta.cos(),theta.sin()),dim=-1).reshape(ctx,hd)
    def rotate(x):
        # x = [batch, head, position, head_dim]; interleaved adjacent pairs
        y=x.reshape(*x.shape[:-1],hd//2,2)
        t=rope[:x.shape[-2]].reshape(1,1,x.shape[-2],hd//2,2)
        a,b=y[...,0],y[...,1]
        c,s=t[...,0],t[...,1]
        return torch.stack((a*c-b*s,a*s+b*c),dim=-1).flatten(-2)
    def rms(x,w):
        return x*torch.rsqrt(x.square().mean(dim=-1,keepdim=True)+1e-5)*w

    class Block(nn.Module):
        def __init__(self):
            super().__init__()
            self.norm1=nn.Parameter(torch.ones(d))
            self.norm2=nn.Parameter(torch.ones(d))
            self.q=nn.Linear(d,d,bias=False)
            self.k=nn.Linear(d,d,bias=False)
            self.v=nn.Linear(d,d,bias=False)
            self.o=nn.Linear(d,d,bias=False)
            self.gate=nn.Linear(d,h,bias=False)
            self.up=nn.Linear(d,h,bias=False)
            self.down=nn.Linear(h,d,bias=False)
        def forward(self,x):
            z=rms(x,self.norm1)
            def split(t):
                return t.reshape(t.shape[0],t.shape[1],heads,hd).transpose(1,2)
            q,k,v=rotate(split(self.q(z))),rotate(split(self.k(z))),split(self.v(z))
            score=q@k.transpose(-2,-1)/math.sqrt(hd)
            mask=torch.ones(x.shape[1],x.shape[1],dtype=torch.bool).triu(1)
            a=score.masked_fill(mask,float("-inf")).softmax(dim=-1)@v
            x=x+self.o(a.transpose(1,2).reshape_as(x))
            z=rms(x,self.norm2)
            return x+self.down(nn.functional.silu(self.gate(z))*self.up(z))

    class Model(nn.Module):
        def __init__(self):
            super().__init__()
            self.embedding=nn.Embedding(vocab,d)
            self.blocks=nn.ModuleList(Block() for _ in range(layers))
            self.norm=nn.Parameter(torch.ones(d))
            self.head=nn.Linear(d,vocab,bias=False)
        def forward(self,t):
            x=self.embedding(t)
            for b in self.blocks:
                x=b(x)
            return self.head(rms(x,self.norm))

    # Train independent document windows with explicit BOS/EOS; padding
    # targets ignored. No cross-document attention or fake canned answers.
    seqs=[[256,*seq,257] for seq in seqs]
    model=Model()
    optim=torch.optim.AdamW(model.parameters(),lr=0.003)
    print(f"NXW2 training | CPU | BPE {len(pairs)} | vocab {vocab}",flush=True)
    for step in range(steps):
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
        loss=nn.functional.cross_entropy(model(x).reshape(-1,vocab),y.reshape(-1),ignore_index=-100)
        optim.zero_grad(set_to_none=True)
        loss.backward()
        nn.utils.clip_grad_norm_(model.parameters(),1.0)
        optim.step()
        if step==0 or (step+1)%50==0 or step+1==steps:
            print(f"step {step+1}/{steps} loss={loss.item():.4f}",flush=True)
    def values(t):
        return t.detach().cpu().contiguous().reshape(-1).tolist()
    weights={"embedding":values(model.embedding.weight),"rope":values(rope),
             "norm":values(model.norm),"head":values(model.head.weight)}
    for i,b in enumerate(model.blocks):
        p=f"layer{i}."
        weights[p+"norm1"]=values(b.norm1)
        weights[p+"norm2"]=values(b.norm2)
        for name in ("q","k","v","o","gate","up","down"):
            weights[p+name]=values(getattr(b,name).weight)
    return pairs,weights

def main():
    p=argparse.ArgumentParser(description=__doc__)
    source=p.add_mutually_exclusive_group(required=True)
    source.add_argument("--train-text",type=pathlib.Path)
    source.add_argument("--json",type=pathlib.Path)
    p.add_argument("--output",type=pathlib.Path,required=True)
    p.add_argument("--dtype",choices=("fp16","int8","int4"),default="int8")
    p.add_argument("--dim",type=int,default=32)
    p.add_argument("--hidden",type=int,default=64)
    p.add_argument("--layers",type=int,default=2)
    p.add_argument("--context",type=int,default=64)
    p.add_argument("--heads",type=int,default=4)
    p.add_argument("--vocab",type=int,default=320)
    p.add_argument("--steps",type=int,default=400)
    p.add_argument("--seed",type=int,default=42)
    a=p.parse_args()
    if a.json:
        obj=json.loads(a.json.read_text(encoding="utf-8"))
        shape=tuple(obj["shape"][k] for k in ("dim","hidden","layers","context","heads"))
        if any(type(x) is not int for x in shape):
            raise ValueError("shape must be integers")
        pairs=[tuple(pair) for pair in obj["merges"]]
        weights=obj["weights"]
    else:
        if not 1<=a.steps<=10000 or not BASE<=a.vocab<=MAX_VOCAB:
            raise ValueError("training arguments")
        shape=(a.dim,a.hidden,a.layers,a.context,a.heads)
        pairs,weights=train(a.train_text,shape,a.vocab,a.steps,a.seed)
    pack(a.output,shape,pairs,weights,a.dtype)

if __name__=="__main__":
    main()
