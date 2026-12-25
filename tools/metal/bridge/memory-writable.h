// 31: whether `[at, at + len)` can be written, as the kernel has it, asked without Wine's process-wide memory lock
// (VirtualQuery holds it while it walks to the end of the region). `answer` 1: every page is mapped and writable;
// 0: some page is not; 2: mapped by something else than Wine (`tag`, a VM_MEMORY_* of a framework or malloc), so
// Wine must be asked: an address the title gave back may be the host's by now.
struct memory_writable_args { u64 at, len, answer, tag; };
static NTSTATUS memory_writable(void *p)
{
    struct memory_writable_args *a = p;
    mach_vm_address_t cur = (mach_vm_address_t)a->at, end = cur + (mach_vm_address_t)(a->len ? a->len : 1);
    a->answer = 0;
    a->tag = 0;
    natural_t depth = 0;
    while (cur < end) {
        mach_vm_address_t start = cur;
        mach_vm_size_t size = 0;
        vm_region_submap_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_SUBMAP_INFO_COUNT_64;
        if (mach_vm_region_recurse(mach_task_self(), &start, &size, &depth, (vm_region_recurse_info_t)&info, &count) != KERN_SUCCESS)
            return 0;
        if (start > cur || size == 0) return 0; // a hole
        if (info.is_submap) { depth++; continue; }
        if (!(info.protection & VM_PROT_WRITE)) return 0;
        if (info.user_tag != 0) { a->answer = 2; a->tag = info.user_tag; return 0; }
        cur = start + size;
        depth = 0;
    }
    a->answer = 1;
    return 0;
}
