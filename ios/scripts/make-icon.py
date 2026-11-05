#!/usr/bin/env python3
"""Render the app's geometric orbit mark. Requires Pillow only to regenerate."""
import math
from pathlib import Path
from PIL import Image, ImageDraw
size = 1024
image = Image.new('RGB', (size,size))
pixels = image.load()
for y in range(size):
    for x in range(size):
        glow = max(0, 1-math.hypot(x-320,y-220)/1100)
        pixels[x,y] = (int(8+8*glow), int(16+26*glow), int(29+37*glow))
draw = ImageDraw.Draw(image)
for inset in (110, 193):
    draw.ellipse((inset,inset,size-inset,size-inset), outline=(29,66,78), width=3)
# The central transmitter and the two radiating arcs form a subtle orbital P.
accent=(78,228,199)
draw.arc((228,210,796,778), 207, 333, fill=accent, width=25)
draw.arc((322,304,702,684), 207,333,fill=accent,width=25)
draw.line((512,518,512,757),fill=accent,width=32)
draw.ellipse((463,456,561,554),fill=accent)
draw.rounded_rectangle((408,753,616,785),radius=16,fill=accent)
draw.ellipse((786,367,834,415),fill=(204,255,246))
output=Path(__file__).resolve().parents[1]/'PlutoSAT/Assets.xcassets/AppIcon.appiconset/AppIcon.png'
image.save(output)
