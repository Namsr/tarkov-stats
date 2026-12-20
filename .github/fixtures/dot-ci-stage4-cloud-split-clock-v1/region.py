"""Same-held disposable raw splice. Source-only core; no CLI or VM authority."""
import fcntl
import hashlib
import os
import stat
import time

CHUNK = 1 << 20
CAP = 6 << 30

def need(ok):
    if not ok:
        raise ValueError("STAGE4_DERIVED_REGION_HOLD")

def stamp(fd, n):
    s = os.fstat(fd)
    need(stat.S_ISREG(s.st_mode) and s.st_size == n)
    return (s.st_dev, s.st_ino, s.st_mode, s.st_uid, s.st_gid, s.st_nlink,
            s.st_size, s.st_ctime_ns, s.st_mtime_ns)

def chunks(fd, off, n, deadline):
    while n:
        need(time.monotonic() < deadline)
        k = min(n, CHUNK)
        got = bytearray()
        while len(got) < k:
            need(time.monotonic() < deadline)
            b = os.pread(fd, k-len(got), off+len(got))
            need(bool(b))
            got.extend(b)
        yield off, got
        off += k
        n -= k

def dig(fd, off, n, deadline):
    h = hashlib.sha256()
    for _, b in chunks(fd, off, n, deadline):
        h.update(b)
    return h.hexdigest()

def splice(raw, root, off, n, size, deadline, edit):
    need(all(type(x) is int for x in (raw, root, off, n, size)))
    need(0 < off < off+n < size <= CAP and not any(x%512 for x in (off,n,size)))
    flags = fcntl.fcntl(raw,fcntl.F_GETFL)
    need(flags & os.O_ACCMODE == os.O_RDWR and not flags & os.O_APPEND)
    pre_raw = stamp(raw, size)
    pre_fs = stamp(root, n)
    need(pre_raw[:2] != pre_fs[:2])
    outside = lambda: (dig(raw, 0, off, deadline),
                       dig(raw, off+n, size-off-n, deadline))
    outside_before = outside()
    before = dig(root, 0, n, deadline)
    need(dig(raw, off, n, deadline) == before)
    need(stamp(raw,size) == pre_raw and stamp(root,n) == pre_fs)
    # Caller binds edit to same held audit, fixed tools, and full semantic readback.
    edit()
    post_fs = stamp(root,n)
    need(stamp(raw,size) == pre_raw and post_fs[:7] == pre_fs[:7])
    after = dig(root, 0, n, deadline)
    need(after != before and stamp(root,n) == post_fs)
    need(fcntl.fcntl(raw,fcntl.F_GETFL) == flags)
    for i, block in chunks(root, 0, n, deadline):
        pos = off+i
        need(off <= pos and pos+len(block) <= off+n)
        current = bytearray()
        for _, piece in chunks(raw,pos,len(block),deadline):
            current.extend(piece)
        if current == block:
            continue
        view = memoryview(block)
        while view:
            need(time.monotonic() < deadline)
            k = os.pwrite(raw,view,pos)
            need(0 < k <= len(view))
            pos += k
            view = view[k:]
    os.fsync(raw)
    post_raw = stamp(raw,size)
    need(post_raw[:7] == pre_raw[:7] and stamp(root,n) == post_fs)
    need(outside() == outside_before and dig(raw,off,n,deadline) == after)
    need(stamp(raw,size) == post_raw and stamp(root,n) == post_fs)
    return (before,after,*outside_before), post_raw, post_fs

def derive(ctx, proposer):
    # ctx is created by the same held audit, never decoded from caller JSON.
    proposal = proposer(ctx.docs, ctx.receipt)
    raw,root,off,n,size,deadline = (ctx.raw_fd,ctx.root_fd,ctx.root_offset,
        ctx.root_length,ctx.virtual_bytes,ctx.deadline)
    proof,raw_stamp,root_stamp = splice(raw,root,off,n,size,deadline,
                                      lambda: ctx.edit_and_verify(proposal))
    # seal_verify must qemu-img check/compare the candidate against this raw fd,
    # and revalidate the signed origin. It has no boot authority.
    result = ctx.seal_verify(raw, proof)
    need(stamp(raw,size) == raw_stamp and stamp(root,n) == root_stamp and
         time.monotonic() < deadline)
    return result
