"""Private pure Stage4 contract. Only pass trusted held-root census output.
Returns an in-memory proposal, never a proof of boot or authority to write.
"""
import hashlib
import re
import yaml

MAIN="/etc/cloud/cloud.cfg"
DIR="/etc/cloud/cloud.cfg.d/"
LOG=DIR+"05_logging.cfg"
NEW=DIR+"99-stage4-nocloud.cfg"
ADD=b"manual_cache_clean: false\nnetwork:\n  config: disabled\ndisable_network_activation: true\n"
POLICY="f42f56af0adb5e6568a3eb02eb0d45721d7a19bde5958764109ee42a0d760dc5"
SHAS=("29192efe1cc29fcaf05ac6a89af3a8093f1e5442df8452f86bd59ee6b9412dcf",
      "b4b8674e13cf47acc4c21b77839cd6b980288376b4a7a550232ccf2a17f61469",
      "293e9a108a3f221925e39c5c275e6285b1b761597a975fe79da72428fbf31a52")
STOCK=dict(status="STATIC_CENSUS_ONLY",
           origin_sha256="8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757",
           virtual_bytes=3758096384, root_offset=1074790400, root_length=2683289088,
           cache="ABSENT_CENSUSED_DIRECTORY",cache_policy="ABSENT",
           datasource="OTHER",datasource_overrides=False,final_module_declarations=1,
           ordered_cfg_sha256=list(SHAS))
KEY="datasource_list"
FORBIDDEN={"network","manual_cache_clean","datasource","merge_how","merge_type",
           "merge","datasource_pkg_list","disable_network_activation","cloud_init_disabled","cloud-init.disabled","ds-identify","ds-identify.cfg"}

def need(ok):
    if not ok:
        raise ValueError("stage4_ram_policy_hold")

def sha(data):
    return hashlib.sha256(data).hexdigest()

def _propose(documents, policy_bytes):
    need(type(policy_bytes) is bytes and sha(policy_bytes)==POLICY)
    policy={}
    exec(compile(policy_bytes,"<pinned-policy>","exec"),policy)
    loader=policy["ExactLoader"]

    def read(raw):
        need(type(raw) is bytes and 0<len(raw)<=65536)
        txt=raw.decode("utf-8","strict")
        need(not any(c in txt for c in ("\r","\0","\ufeff","\x85","\u2028","\u2029")))
        ldr=loader(txt)
        try:
            root=ldr.get_single_node()
            parsed=ldr.construct_document(root) if root is not None else None
        finally:
            ldr.dispose()
        need(parsed is None or type(parsed) is dict)
        return txt,root,parsed or {}

    need(type(documents) is tuple and len(documents)==3)
    for entry in documents:
        need(type(entry) is tuple and len(entry)==2 and type(entry[0]) is str and type(entry[1]) is bytes)
    paths=tuple(p for p,_ in documents)
    need(paths[0]==MAIN and paths[1:]==tuple(sorted(paths[1:])) and len(set(paths))==len(paths))
    need(all(re.fullmatch(re.escape(DIR)+r"[A-Za-z0-9][A-Za-z0-9_.-]*[.]cfg",p) for p in paths[1:]))
    need(NEW not in paths and NEW>paths[-1])
    need(paths.count(LOG)==1)
    lexical=[]
    dslex=re.compile(rb"""datasource_list["\']*[ \t]*:""")
    writer=[]
    safe=[]
    after=[]
    for p,b in documents:
        matches=[row for row in b.split(b"\n") if not row.startswith(b"#") and dslex.search(row)]
        lexical.extend((p,row) for row in matches)
        if p==LOG:
            need(len(b)==2071 and sha(b)==SHAS[1])
            after.append((p,b))
            continue
        txt,root,data=read(b)
        need(not (data.keys() & FORBIDDEN))
        if KEY in data:
            need(type(data[KEY]) is list and bool(data[KEY]) and
                 all(type(x) is str and re.fullmatch(r"[A-Za-z0-9_]+",x) for x in data[KEY]))
            need(data[KEY]!=["NoCloud"])
            span=[node for key,node in root.value if key.value==KEY]
            need(len(span)==1 and isinstance(span[0],yaml.SequenceNode) and span[0].flow_style)
            keynode=[key for key,_ in root.value if key.value==KEY][0]
            m,n=span[0].start_mark,span[0].end_mark
            need(m.line==n.line==keynode.start_mark.line and keynode.start_mark.column==0)
            a,z=m.index,n.index
            line_start=txt.rfind("\n",0,a)+1
            tail=txt[z:].split("\n",1)[0]
            need(re.fullmatch(r"datasource_list:[ \t]*",txt[line_start:a])
                 and re.fullmatch(r"\[[A-Za-z0-9_, \t]+\]",txt[a:z])
                 and re.fullmatch(r"[ \t]*(?:#.*)?",tail))
            b2=(txt[:a]+"[NoCloud]"+txt[z:]).encode("utf-8")
            need(read(b2)[2]==dict(data,**{KEY:["NoCloud"]}))
            writer.append((p,txt[line_start:].split("\n",1)[0].encode("utf-8")))
            b=b2
        after.append((p,b))
        safe.append(b)
    need(len(writer)==1 and lexical==writer)
    need(read(ADD)[2]=={"manual_cache_clean":False,"network":{"config":"disabled"},"disable_network_activation":True})
    need(policy["check"]([*safe,ADD],pinned_default_false=False)=="STATIC_POLICY_SHAPE_ONLY")
    return (*after,(NEW,ADD))

def propose(census, documents, policy_bytes):
    need(type(census) is dict and census==STOCK)
    need(type(documents) is tuple and len(documents)==3)
    need(all(type(e) is tuple and len(e)==2 and type(e[1]) is bytes and 0<len(e[1])<=65536 for e in documents))
    need(tuple(sha(e[1]) for e in documents)==SHAS)
    try:
        return _propose(documents,policy_bytes)
    except (yaml.YAMLError,UnicodeError,TypeError):
        raise ValueError("stage4_ram_policy_hold") from None
