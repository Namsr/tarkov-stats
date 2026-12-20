"""Source-key continuity draft; not a current certificate or signature check."""
import hashlib
import io
import lzma
import os
import stat
import re
import sys
import tarfile

SIZE=20236
SHA="aecd455ae15561371d6e454f121f079f0641d5e1b579a5563a2bc363fc74aa2e"
# Closed two-form policy, not an assertion about the actual archive.
MEMBER="keyrings/ubuntu-cloudimage-keyring.gpg"
ROOT=re.compile(r"ubuntu-keyring(?:[-_]2023[.]11[.]28[.]1)?")
CAP=2*1024*1024

class Hold(ValueError):
    pass

def _held(path,size,sha):
    try:
        fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC)
        try:
            a=os.fstat(fd)
            if not stat.S_ISREG(a.st_mode) or a.st_nlink!=1 or a.st_size!=size:
                raise Hold("SOURCE_TRUST")
            with os.fdopen(os.dup(fd),"rb") as f:
                data=f.read(size+1)
            b=os.fstat(fd)
            def witness(s):
                return (s.st_dev,s.st_ino,s.st_mode,s.st_nlink,s.st_size,s.st_mtime_ns,s.st_ctime_ns)
            if (witness(a)!=witness(b) or len(data)!=size
                or hashlib.sha256(data).hexdigest()!=sha):
                raise Hold("SOURCE_TRUST")
            return data
        finally:
            os.close(fd)
    except OSError:
        raise Hold("SOURCE_TRUST") from None

def _member(data):
    try:
        d=lzma.LZMADecompressor(format=lzma.FORMAT_XZ,memlimit=32*1024*1024)
        raw=d.decompress(data,max_length=CAP+1)
        if not raw or len(raw)>CAP or not d.eof or d.unused_data or d.check!=lzma.CHECK_CRC64:
            raise Hold("SOURCE_XZ")
    except (lzma.LZMAError,EOFError):
        raise Hold("SOURCE_XZ") from None
    found=None
    try:
        with tarfile.open(fileobj=io.BytesIO(raw),mode="r:") as tf:
            for i,m in enumerate(tf):
                if i>=256:
                    raise Hold("SOURCE_MEMBER")
                name=m.name.removeprefix("./")
                if name.rsplit("/",1)[-1]!=MEMBER.rsplit("/",1)[-1]:
                    continue
                head, sep, remainder=name.partition("/")
                exact=name==MEMBER or (bool(sep) and ROOT.fullmatch(head) and remainder==MEMBER)
                if (not exact or found is not None or m.type not in (tarfile.REGTYPE,tarfile.AREGTYPE)
                    or m.linkname or m.sparse is not None or m.pax_headers or not 1<=m.size<=65536):
                    raise Hold("SOURCE_MEMBER")
                f=tf.extractfile(m)
                if f is None:
                    raise Hold("SOURCE_MEMBER")
                found=f.read(m.size+1)
                if len(found)!=m.size:
                    raise Hold("SOURCE_MEMBER")
            end=tf.offset
        if found is None or end<0 or end%512 or len(raw)-end<1024 or any(raw[end:]):
            raise Hold("SOURCE_MEMBER")
        return found
    except (tarfile.TarError,OSError,EOFError):
        raise Hold("SOURCE_MEMBER") from None

def candidate(path):
    # Return bytes only to private, isolated GPG caller; never print them.
    return _member(_held(path,SIZE,SHA))


if __name__=="__main__":
    try:
        if len(sys.argv)!=2 or sys.argv[1]!="ubuntu-keyring_2023.11.28.1.tar.xz":
            raise Hold("SOURCE_TRUST")
        result=candidate(sys.argv[1])
    except Hold:
        sys.exit(75)
    sys.stdout.buffer.write(result)
