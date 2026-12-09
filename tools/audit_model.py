"""Read local model config and safetensors headers only, never tensor data.
Report serialized parameter counts, dtype sizes, shard mapping and potential
expert tensor layouts. This is a migration inventory, not a model converter.
"""
import argparse
import collections
import json
import math
import pathlib
import struct

MAX_HEADER = 64 * 1024 * 1024
CONFIG_KEYS = (
    "model_type", "architectures", "hidden_size", "intermediate_size",
    "num_hidden_layers", "num_attention_heads", "num_key_value_heads",
    "head_dim", "vocab_size", "max_position_embeddings", "rope_theta",
    "rope_scaling", "rms_norm_eps", "hidden_act", "tie_word_embeddings",
    "num_experts", "num_local_experts", "num_experts_per_tok",
    "n_routed_experts", "n_shared_experts", "num_shared_experts",
    "moe_intermediate_size", "expert_intermediate_size", "moe_layer_freq",
    "first_k_dense_replace", "norm_topk_prob", "scoring_func",
    "router_aux_loss_coef", "routed_scaling_factor", "quantization_config",
)

def unique_object(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError(f"duplicate JSON key {key}")
        result[key] = value
    return result

def read_json(path):
    if path.stat().st_size > MAX_HEADER:
        raise ValueError(f"JSON file too large: {path.name}")
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)

def header(path):
    with path.open("rb") as f:
        raw = f.read(8)
        if len(raw) != 8:
            raise ValueError(f"short header: {path.name}")
        length, = struct.unpack("<Q", raw)
        if not 2 <= length <= MAX_HEADER or 8 + length > path.stat().st_size:
            raise ValueError(f"invalid header length: {path.name}")
        data = f.read(length)
        if len(data) != length:
            raise ValueError(f"short header read: {path.name}")
        info = json.loads(data, object_pairs_hook=unique_object)
    size = path.stat().st_size - 8 - length
    ranges = []
    tensors = {}
    if not isinstance(info, dict):
        raise ValueError("invalid safetensors header")
    for name, entry in info.items():
        if name == "__metadata__":
            continue
        shape = entry["shape"]
        dtype = entry["dtype"]
        lo, hi = entry["data_offsets"]
        if not isinstance(shape, list) or len(shape) > 16 or any(type(x) is not int or x < 0 for x in shape):
            raise ValueError(f"invalid shape: {name}")
        if type(lo) is not int or type(hi) is not int or not 0 <= lo <= hi <= size:
            raise ValueError(f"invalid offsets: {name}")
        if not isinstance(dtype, str):
            raise ValueError(f"invalid dtype: {name}")
        ranges.append((lo, hi))
        tensors[name] = {"shape": shape, "dtype": dtype, "elements": math.prod(shape),
                         "bytes": hi-lo, "shard": path.name}
    end = 0
    for lo, hi in sorted(ranges):
        if lo != end:
            raise ValueError(f"gap or overlap in {path.name}")
        end = hi
    if end != size:
        raise ValueError(f"unindexed data in {path.name}")
    return tensors

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model", type=pathlib.Path, required=True)
    p.add_argument("--output", type=pathlib.Path)
    a = p.parse_args()
    root = a.model
    config = read_json(root / "config.json")
    if not isinstance(config, dict):
        raise ValueError("invalid model config")
    files = sorted(root.glob("*.safetensors"))
    if not files:
        raise ValueError("no local safetensors shards")
    tensors = {}
    for path in files:
        for name, item in header(path).items():
            if name in tensors:
                raise ValueError(f"duplicate tensor: {name}")
            tensors[name] = item
    index_path = root / "model.safetensors.index.json"
    if index_path.exists():
        index = read_json(index_path)["weight_map"]
        actual = {name: item["shard"] for name, item in tensors.items()}
        if index != actual:
            raise ValueError("index does not match local shard headers")
    groups = collections.defaultdict(lambda: {"tensors": 0, "elements": 0, "bytes": 0})
    for item in tensors.values():
        group = groups[item["dtype"]]
        group["tensors"] += 1
        group["elements"] += item["elements"]
        group["bytes"] += item["bytes"]
    # Names are hints, not an architecture parser or proof of expert routing.
    hints = {name: item for name, item in tensors.items()
             if any(part in name.lower() for part in ("expert", "router", "moe"))}
    total = sum(v["elements"] for v in tensors.values())
    result = {
        "config": {key: config[key] for key in CONFIG_KEYS if key in config},
        "serialized_elements": total,
        "serialized_bytes": sum(v["bytes"] for v in tensors.values()),
        "dtype_summary": dict(groups),
        "shards": len(files),
        "expert_name_hints": len(hints),
        "expert_tensor_examples": dict(list(hints.items())[:32]),
        "largest_tensors": dict(sorted(tensors.items(), key=lambda p: -p[1]["bytes"])[:20]),
        "index_verified": index_path.exists(),
        "note": "Headers only. Serialized elements may differ from unique logical parameters; packed quantized tensors are not logical parameter counts. No inference or weights converted.",
    }
    text = json.dumps(result, indent=2, ensure_ascii=False)
    if a.output:
        a.output.write_text(text + "\n", encoding="utf-8")
    print(text)

if __name__ == "__main__":
    main()
