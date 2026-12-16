import re,sys
def methods(path):
    src=open(path).read()
    # strip comments
    src=re.sub(r'/\*.*?\*/','',src,flags=re.S)
    src=re.sub(r'//[^\n]*','',src)
    i=src.index('interface')
    body=src[src.index('{',i)+1:src.rindex('}')]
    # strip annotations with parens: @JavaPassthrough(annotation="...")
    body=re.sub(r'@\w+\((?:[^()"]|"[^"]*"|\([^()]*\))*\)','',body)
    body=re.sub(r'@\w+','',body)
    out=[]
    for stmt in body.split(';'):
        s=' '.join(stmt.split())
        if not s or '(' not in s: continue
        if s.startswith('const') or re.match(r'^(const|parcelable)',s): continue
        m=re.match(r'^(oneway\s+)?(.+?)\s+(\w+)\s*\((.*)\)\s*$',s)
        if not m: print('UNPARSED',s,file=sys.stderr); continue
        out.append((bool(m.group(1)),m.group(2).strip(),m.group(3),m.group(4).strip()))
    return out
if __name__=='__main__':
    for ow,ret,name,args in methods(sys.argv[1]): print(('oneway ' if ow else '')+ret,name,'('+args+')')
