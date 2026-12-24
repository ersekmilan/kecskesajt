#include <metal_stdlib>
#include <metal_simdgroup_matrix>
using namespace metal;

struct Params {
    uint outputBase, leftBase, rightBase, reserved;
    uint rows, inner, cols, segment;
};

template<bool nativeHalf>
inline void vectors(device const half *left, device const half4 *right, device half4 *output,
                    Params params, uint2 group, uint2 lane) {
    uint row = group.x*64 + lane.y*4;
    uint col = group.y*64 + lane.x*4;
    if (row >= params.rows || col >= params.cols) return;
    uint end = min(params.inner, (params.segment+1)*256);
    half4 sums[4] = {};
    for (uint base = params.segment*256; base < end; base += 4) {
        device const half4 *block = right + params.rightBase*2 + (base*params.cols+col)/4;
        uint stride = params.cols/4;
        half4 first = block[0], second = block[stride], third = block[2*stride], fourth = block[3*stride];
        for (uint index=0; index<4; index++) {
            half4 values = ((device const half4 *)(left + params.leftBase*8 + (row+index)*params.inner + base))[0];
            half4 low, high;
            if (nativeHalf) {
                low = fma(half4(values.x),first,values.y*second);
                high = fma(half4(values.z),third,values.w*fourth);
            } else {
                half4 odd = half4(float(values.y)*float4(second));
                half4 last = half4(float(values.w)*float4(fourth));
                low = half4(fma(float4(values.x),float4(first),float4(odd)));
                high = half4(fma(float4(values.z),float4(third),float4(last)));
            }
            sums[index] += low + high;
        }
    }
    for (uint index=0; index<4; index++)
        output[params.outputBase*2 + ((row+index)*params.cols+col)/4] += sums[index];
}

kernel void layout_reference(device const half *left [[buffer(0)]], device const half4 *right [[buffer(1)]],
    device half4 *output [[buffer(2)]], constant Params &params [[buffer(3)]],
    uint2 group [[threadgroup_position_in_grid]], uint2 lane [[thread_position_in_threadgroup]]) {
    vectors<false>(left,right,output,params,group,lane);
}

kernel void layout_half4(device const half *left [[buffer(0)]], device const half4 *right [[buffer(1)]],
    device half4 *output [[buffer(2)]], constant Params &params [[buffer(3)]],
    uint2 group [[threadgroup_position_in_grid]], uint2 lane [[thread_position_in_threadgroup]]) {
    vectors<true>(left,right,output,params,group,lane);
}

kernel void layout_simd(device const half *left [[buffer(0)]], device const half *right [[buffer(1)]],
    device half *output [[buffer(2)]], constant Params &params [[buffer(3)]],
    uint2 group [[threadgroup_position_in_grid]], uint subgroup [[simdgroup_index_in_threadgroup]]) {
    uint row = group.x*64 + (subgroup/2)*16;
    uint col = group.y*64 + (subgroup%2)*32;
    if (row >= params.rows || col >= params.cols) return;
    uint end = min(params.inner, (params.segment+1)*256);
    simdgroup_half8x8 sums[8];
    for (uint index=0; index<8; index++)
        sums[index] = make_filled_simdgroup_matrix<half,8,8>(half(0));
    for (uint base=params.segment*256; base<end; base+=8) {
        simdgroup_half8x8 top, bottom;
        device const half *block = left+params.leftBase*8+row*params.inner+base;
        simdgroup_load(top,block,params.inner);
        if (row+8 < params.rows) simdgroup_load(bottom,block+8*params.inner,params.inner);
        for (uint column=0; column<4; column++) {
            if (col+8*column >= params.cols) continue;
            simdgroup_half8x8 rhs;
            simdgroup_load(rhs,right+params.rightBase*8+base*params.cols+col+8*column,params.cols);
            simdgroup_multiply_accumulate(sums[column],top,rhs,sums[column]);
            if (row+8 < params.rows)
                simdgroup_multiply_accumulate(sums[column+4],bottom,rhs,sums[column+4]);
        }
    }
    for (uint tile=0; tile<8; tile++) {
        uint startRow=row+(tile/4)*8, startCol=col+(tile%4)*8;
        if (startRow>=params.rows || startCol>=params.cols) continue;
        device half *target = output+params.outputBase*8+startRow*params.cols+startCol;
        simdgroup_half8x8 sum = sums[tile];
        simdgroup_half8x8 previous;
        simdgroup_load(previous,target,params.cols);
        for (uint index=0; index<2; index++)
            sum.thread_elements()[index] += previous.thread_elements()[index];
        simdgroup_store(sum,target,params.cols);
    }
}
