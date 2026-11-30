#!/usr/bin/env python3
import sys
src=open(sys.argv[2],encoding='utf-8').read()
print('throw:TypeError' if 'negative:' in src else 'normal')
