"""Pack a bounded NXW decoder from real compatible weights, or train a small
byte decoder on a user-supplied UTF-8 corpus. Not a converter for KLAREN 20.9B.
JSON pack mode uses only the Python standard library. Training requires torch.
"""
import argparse
import json
import math
import pathlib
import struct
import zlib

VOCAB = 258
ONE = 65536

def spec(d, h, layers, ctx):
    if not (4 <= d <= 64 and 4 <= h <= 128 and 1 <= layers <= 4 and 2 <= ctx <= 64):
        raise ValueError("unsupported NXW shape")
    shapes = [("embedding", (VOCAB, d)), ("position", (ctx, d))]
    for i in range(layers):
        p = f"layer{i}."
        shapes += [(p+"norm1", (d,)), (p+"q", (d,d)), (p+"k", (d,d)),
                   (p+"v", (d,d)), (p+"o", (d,d)), (p+"norm2", (d,)),
                   (p+"up", (h,d)), (p+"down", (d,h))]
    return shapes + [("norm", (d,)), ("head", (VOCAB,d))]

def flatten(x):
    if isinstance(x, list):
        for v in x:
            yield from flatten(v)
    elif isinstance(x, (int, float)) and not isinstance(x, bool):
        yield float(x)
    else:
        raise ValueError("weights must be numeric arrays")

def encode(values, dtype):
    if any(not math.isfinite(x) or abs(x) > 16 for x in values):
        raise ValueError("weights must be finite and in [-16,16]")
    if dtype == "fp16":
        return struct.pack("<I", 0) + struct.pack(f"<{len(values)}e", *values)
    maxq = 127 if dtype == "int8" else 7
    scale = max(1, math.ceil(max(map(abs, values), default=0) * ONE / maxq))
    # Keep decoded weights within runtime bounds even after rounding.
    qlim = min(maxq, 16 * ONE // scale)
    q = [max(-qlim, min(qlim, round(v * ONE / scale))) for v in values]
    if dtype == "int8":
        data = bytes(v & 255 for v in q)
    else:
        data = bytearray((len(q)+1)//2)
        for i,v in enumerate(q):
            data[i//2] |= (v & 15) << (4*(i%2))
    return struct.pack("<I", scale) + data

def pack(out, shape, weights, dtype):
    d,h,layers,ctx = shape
    tensors = spec(*shape)
    if set(weights) != {name for name,_ in tensors}:
        raise ValueError("missing or unexpected tensor names")
    payload = bytearray()
    for name,dims in tensors:
        values = list(flatten(weights[name]))
        if len(values) != math.prod(dims):
            raise ValueError(f"{name}: expected {dims}, got {len(values)} values")
        payload += encode(values, dtype)
    if len(payload)+32 > 512*1024:
        raise ValueError("NXW file exceeds 512 KiB limit")
    code = {"fp16":1,"int8":2,"int4":3}[dtype]
    header = struct.pack("<8s6H3I", b"NXKLR001", d,h,layers,ctx,VOCAB,code,
                         len(payload),zlib.crc32(payload),0)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(header+payload)
    print(f"NXW: {out} | {dtype} | {len(header)+len(payload)} bytes | CRC32 {zlib.crc32(payload):08x}")

def train(path, shape, steps, seed):
    import torch
    from torch import nn
    d,h,layers,ctx = shape
    spec(*shape)
    torch.manual_seed(seed)
    torch.set_num_threads(2)

    class Block(nn.Module):
        def __init__(self):
            super().__init__()
            self.norm1 = nn.Parameter(torch.ones(d))
            self.norm2 = nn.Parameter(torch.ones(d))
            self.q = nn.Linear(d,d,bias=False)
            self.k = nn.Linear(d,d,bias=False)
            self.v = nn.Linear(d,d,bias=False)
            self.o = nn.Linear(d,d,bias=False)
            self.up = nn.Linear(d,h,bias=False)
            self.down = nn.Linear(h,d,bias=False)

        def forward(self,x):
            z = rms(x,self.norm1)
            q,k,v = self.q(z),self.k(z),self.v(z)
            score = q @ k.transpose(-2,-1) / math.sqrt(d)
            mask = torch.ones(x.shape[1],x.shape[1],dtype=torch.bool).triu(1)
            a = score.masked_fill(mask, float("-inf")).softmax(dim=-1) @ v
            x = x + self.o(a)
            return x + self.down(self.up(rms(x,self.norm2)).relu())

    def rms(x,w):
        return x * torch.rsqrt(x.square().mean(dim=-1,keepdim=True)+1e-5) * w

    class Model(nn.Module):
        def __init__(self):
            super().__init__()
            self.embedding = nn.Embedding(VOCAB,d)
            self.position = nn.Embedding(ctx,d)
            self.blocks = nn.ModuleList(Block() for _ in range(layers))
            self.norm = nn.Parameter(torch.ones(d))
            self.head = nn.Linear(d,VOCAB,bias=False)

        def forward(self,t):
            x = self.embedding(t) + self.position(torch.arange(t.shape[1]))
            for b in self.blocks:
                x = b(x)
            return self.head(rms(x,self.norm))

    raw = path.read_bytes()
    if not raw or len(raw)>1024*1024:
        raise ValueError("training corpus must be 1..1048576 bytes")
    raw.decode("utf-8")
    # Train next-byte prediction, with explicit document boundaries.
    tokens = []
    for line in raw.splitlines():
        if line:
            tokens.extend([256,*line,257])
    if not tokens:
        raise ValueError("empty corpus")
    tokens *= max(1,(ctx+2+len(tokens)-1)//len(tokens))
    data = torch.tensor(tokens,dtype=torch.long)
    model = Model()
    optim = torch.optim.AdamW(model.parameters(),lr=0.003)
    for step in range(steps):
        starts = torch.randint(0,len(data)-ctx,(8,))
        idx = starts[:,None]+torch.arange(ctx+1)[None,:]
        seq = data[idx]
        logits = model(seq[:,:-1])
        loss = nn.functional.cross_entropy(logits.reshape(-1,VOCAB),seq[:,1:].reshape(-1))
        optim.zero_grad(set_to_none=True)
        loss.backward()
        nn.utils.clip_grad_norm_(model.parameters(),1.0)
        optim.step()
        if step==0 or (step+1)%50==0 or step+1==steps:
            print(f"step {step+1}/{steps} loss={loss.item():.4f}",flush=True)
    def values(t):
        return t.detach().cpu().contiguous().reshape(-1).tolist()
    weights = {"embedding":values(model.embedding.weight),"position":values(model.position.weight),
               "norm":values(model.norm),"head":values(model.head.weight)}
    for i,b in enumerate(model.blocks):
        p = f"layer{i}."
        weights[p+"norm1"] = values(b.norm1)
        weights[p+"norm2"] = values(b.norm2)
        for name in ("q","k","v","o","up","down"):
            weights[p+name] = values(getattr(b,name).weight)
    return weights

def main():
    p = argparse.ArgumentParser(description=__doc__)
    source = p.add_mutually_exclusive_group(required=True)
    source.add_argument("--json",type=pathlib.Path,help="compatible shape and named weights")
    source.add_argument("--train-text",type=pathlib.Path,help="train a new miniature model using torch")
    p.add_argument("--output",type=pathlib.Path,required=True)
    p.add_argument("--dtype",choices=("fp16","int8","int4"),default="int8")
    p.add_argument("--dim",type=int,default=16)
    p.add_argument("--hidden",type=int,default=32)
    p.add_argument("--layers",type=int,default=1)
    p.add_argument("--context",type=int,default=32)
    p.add_argument("--steps",type=int,default=250)
    p.add_argument("--seed",type=int,default=42)
    a = p.parse_args()
    if a.json:
        obj=json.loads(a.json.read_text(encoding="utf-8"))
        shape=tuple(obj["shape"][k] for k in ("dim","hidden","layers","context"))
        if any(type(x) is not int for x in shape):
            raise ValueError("shape dimensions must be integers")
        weights=obj["weights"]
    else:
        if not 1<=a.steps<=10000:
            raise ValueError("steps must be 1..10000")
        shape=(a.dim,a.hidden,a.layers,a.context)
        weights=train(a.train_text,shape,a.steps,a.seed)
    pack(a.output,shape,weights,a.dtype)

if __name__=="__main__":
    main()
