#!/usr/bin/env python3
import base64,json,sys
spec=json.load(open(sys.argv[1],encoding='utf-8'))
print(json.dumps({'engine':'reference','caseId':spec['caseId'],'kind':spec['kind'],'width':1,'height':1,'payloadBase64':base64.b64encode(bytes([1,0,0,255])).decode()}))
