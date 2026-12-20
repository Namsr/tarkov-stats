"""Conservative partial check for already authenticated cloud-init text.
No file discovery, disk tooling, subprocesses or claim of effective config.
Call only after offline exhaustive source census on exact signed base or
independently verified derived image. Multiple writers to critical keys
are refused rather than approximating cloud-init merges.
"""
import yaml
from yaml.events import AliasEvent
class ExactLoader(yaml.SafeLoader):
 def compose_node(self,parent,index):
  if self.check_event(AliasEvent):raise ValueError("aliases unsupported")
  event=self.peek_event()
  if getattr(event,"anchor",None) or getattr(event,"tag",None):raise ValueError("anchors/tags unsupported")
  return super().compose_node(parent,index)
 def construct_mapping(self,node,deep=False):
  out={}
  for k,v in node.value:
   key=self.construct_object(k,deep=deep)
   if type(key)is not str or key in out or key=="<<":raise ValueError("duplicate or non-string key")
   out[key]=self.construct_object(v,deep=deep)
  return out
def need(test):
 if not test:raise ValueError("preboot policy hold")
def check(documents,*,pinned_default_false):
 need(type(documents)is list and 1<=len(documents)<=64 and type(pinned_default_false)is bool)
 vals={k:[] for k in ("manual_cache_clean","datasource_list","datasource","cloud_final_modules")}
 for b in documents:
  need(type(b)is bytes and 0<len(b)<=65536)
  obj=yaml.load(b,Loader=ExactLoader)
  need(type(obj)is dict or obj is None)
  for k in vals:
   if obj and k in obj:vals[k].append(obj[k])
 need(all(len(v)<=1 for v in vals.values()))
 need((not vals["manual_cache_clean"] and pinned_default_false)
      or (len(vals["manual_cache_clean"])==1 and vals["manual_cache_clean"][0] is False))
 # Only this strict config is supported, not a proof via guessed order.
 need(vals["datasource_list"]==[["NoCloud"]])
 # Reject seedfrom/local override: audit ds-identify, kernel and DMI separately.
 need(not vals["datasource"] or vals["datasource"]==[{}])
 need(len(vals["cloud_final_modules"])==1 and type(vals["cloud_final_modules"][0])is list)
 names=[n.replace("-","_") if type(n)is str else None for n in vals["cloud_final_modules"][0]]
 def one(name):
  need(names.count(name)==1);return names.index(name)
 # Only plain power module registration; no altered frequency/args supported.
 need(one("scripts_user")<one("power_state_change"))
 return "STATIC_POLICY_SHAPE_ONLY"
