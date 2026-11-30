#!/usr/bin/env python3
import json,sys
# Explicit smoke adapter with a tiny deterministic tag tokenizer for the fixture contract.
# It is intentionally labeled a fixture adapter, not an HTML engine or upstream oracle.
data=json.load(open(sys.argv[1],encoding='utf-8'))
case=data['tests'][int(sys.argv[2])]
text=case['input']
tokens=[]
pos=0
while pos < len(text):
    if text.startswith('</',pos):
        end=text.index('>',pos)+1
        tokens.append(['EndTag',text[pos+2:end-1].lower()])
        pos=end
    elif text[pos]=='<':
        end=text.index('>',pos)+1
        tokens.append(['StartTag',text[pos+1:end-1].lower(),{}])
        pos=end
    else:
        nxt=text.find('<',pos)
        if nxt < 0:nxt=len(text)
        tokens.append(['Character',text[pos:nxt]])
        pos=nxt
print(json.dumps({'tokens':tokens,'errors':case.get('errors',[])},separators=(',',':')))
