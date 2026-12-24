struct MatrixRoot {
    uint words[8];
    device const uint *formats;
};

struct MatrixSlot {
    device const Params *pointer;
    ulong view, length;
};

kernel void guarded_matrix(device const ulong *heap [[buffer(0)]], constant MatrixRoot &root [[buffer(2)]],
    device uint4 *route [[buffer(3)]], constant ulong *snapshot [[buffer(4)]],
    device const half *left [[buffer(5)]], device const half4 *right [[buffer(6)]], device half4 *output [[buffer(7)]],
    uint2 group [[threadgroup_position_in_grid]], uint2 lane [[thread_position_in_threadgroup]],
    uint2 grid [[threadgroups_per_grid]]) {
    uint slot=root.words[4]>>5;
    uint reason=0;
    for (uint index=0; index<12; index++)
        if (heap[slot*3+index]!=snapshot[index]) reason=1;
    for (uint index=0; index<3; index++)
        if (root.formats[slot+index]!=8) reason=2;
    Params params={};
    if (!reason) {
        params=*reinterpret_cast<device const MatrixSlot *>(heap+slot*3+9)->pointer;
        uint rows=params.rows, cols=params.cols, inner=params.inner;
        if (!rows || !cols || !inner || ((rows|cols|inner)&7) || rows>256 || cols>256 || inner>1536 ||
            params.segment>=(inner+255)/256 || grid.x!=(rows+63)/64 || grid.y!=(cols+63)/64) reason=3;
        else if (ulong(params.rightBase)*16+inner*cols*2>uint(snapshot[2]) ||
                 ulong(params.outputBase)*16+rows*cols*2>uint(snapshot[5]) ||
                 ulong(params.leftBase)*16+rows*inner*2>uint(snapshot[8])) reason=4;
    }
    if (all(group==0) && all(lane==0)) *route=uint4(reason ? grid.x : 0,grid.y,1,reason);
    if (!reason) vectors<false>(left,right,output,params,group,lane);
}
