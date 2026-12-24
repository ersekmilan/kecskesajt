#!/bin/sh
# Compare both variants of the bridge kernel on a Metal device, without title data.
set -eu
cd "$(dirname "$0")/../../.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp/clamp.metal" "$tmp/check.swift"; rmdir "$tmp"' EXIT
sed -n '/^static const char \*CLAMP_SOURCE =/,/^    ".*";$/p' tools/macos/metal-bridge.sh |
    sed -n 's/^    "\(.*\)\\n";*$/\1/p' > "$tmp/clamp.metal"
cat > "$tmp/check.swift" <<'SWIFT'
import Foundation
import Metal

let device = MTLCreateSystemDefaultDevice()!
let queue = device.makeCommandQueue()!
let source = try String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8)
func pipeline(fast: Bool, mesh: Bool) throws -> MTLComputePipelineState {
    let options = MTLCompileOptions()
    var flags = [String: NSNumber]()
    if fast { flags["FAST_SINGLE_RECORD"] = 1 }
    if mesh { flags["MESH_N00"] = 1 }
    options.preprocessorMacros = flags
    let library = try device.makeLibrary(source: source, options: options)
    return try device.makeComputePipelineState(function: library.makeFunction(name: "clamp_batch")!)
}

let args = device.makeBuffer(length: 32, options: .storageModeShared)!
let output = device.makeBuffer(length: 64, options: .storageModeShared)!
func run(_ pipeline: MTLComputePipelineState, kind: UInt32, count: UInt32, budget: UInt32) -> Data {
    let input: [UInt32] = [3, 2, 1, 0, 0, count]
    input.withUnsafeBytes { args.contents().copyMemory(from: $0.baseAddress!, byteCount: $0.count) }
    // One ClampJob. Output starts after the budget and a padding word.
    let job: [UInt64] = [args.gpuAddress, args.gpuAddress + 20, 8 | UInt64(kind) << 32,
                         20 | 1 << 32, 1 | 65535 << 32, 32]
    memset(output.contents(), 0xaa, output.length)
    output.contents().storeBytes(of: budget, as: UInt32.self)
    let buffer = queue.makeCommandBuffer()!
    let encoder = buffer.makeComputeCommandEncoder()!
    encoder.setComputePipelineState(pipeline)
    job.withUnsafeBytes { encoder.setBytes($0.baseAddress!, length: $0.count, index: 0) }
    encoder.setBuffer(output, offset: 0, index: 1)
    encoder.setBuffer(output, offset: 0, index: 2)
    encoder.useResource(args, usage: .read)
    encoder.dispatchThreadgroups(MTLSize(width: 1, height: 1, depth: 1),
                                 threadsPerThreadgroup: MTLSize(width: 64, height: 1, depth: 1))
    encoder.endEncoding()
    buffer.commit()
    buffer.waitUntilCompleted()
    precondition(buffer.status == .completed)
    return Data(bytes: output.contents(), count: output.length)
}

for mesh in [false, true] {
    let original = try pipeline(fast: false, mesh: mesh)
    let fast = try pipeline(fast: true, mesh: mesh)
    for kind in UInt32(0)...5 {
        for count: UInt32 in [0, 1] {
            for budget: UInt32 in [0, (1 << 27) - 6, (1 << 27) - 1, 1 << 27] {
                let a = run(original, kind: kind, count: count, budget: budget)
                let b = run(fast, kind: kind, count: count, budget: budget)
                precondition(a == b, "kind \(kind), count \(count), budget \(budget), mesh \(mesh)")
            }
        }
    }
}
print("Single-record clamp matches the original kernel on", device.name)
SWIFT
swift "$tmp/check.swift" "$tmp/clamp.metal"
