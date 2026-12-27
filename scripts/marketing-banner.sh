#!/usr/bin/env bash
set -euo pipefail
if (( $# > 2 )); then
    echo "Usage: $0 [SCREENSHOT.png [BANNER.png]]" >&2
    exit 2
fi
shot=${1:-target/radar-marketing.png}
output=${2:-assets/marketing/radar-banner.png}
art=assets/marketing

if [[ ! -f "$shot" ]]; then
    echo "Missing screenshot: $shot. Run 'just marketing-shot' or pass an existing capture." >&2
    exit 1
fi

round_window='roundrectangle 0,0 %[fx:w-1],%[fx:h-1] 18,18'
rsvg-convert -w 112 assets/icon/radar.svg |
magick -respect-parentheses "$art/marketing-bg.png" \
    -resize '1672x1041^' -gravity center -extent 1672x1041 +repage \
    \( png:- -background none -gravity center \
       \( -fill white -font DejaVu-Sans-Bold -pointsize 96 -kerning -5 label:Radar -trim +repage \
          -gravity west -splice 24x0 \) +append \) \
    -gravity north -geometry +0+52 -composite +geometry \
    \( "$shot" -resize 1228x768 +repage \
       \( +clone -alpha off -fill black -colorize 100 -fill white -draw "$round_window" \) \
       -alpha off -compose CopyOpacity -composite -compose Over \
       -fill none -stroke '#81909c' -strokewidth 1 -draw "$round_window" \
       \( +clone -background black -shadow 60x12+0+10 \) \
       +swap -background none -layers merge +repage \) \
    -gravity north -geometry +0+196 -composite +geometry \
    \( +clone -alpha off -fill black -colorize 100 -fill white \
       -draw 'roundrectangle 0,0 %[fx:w-1],%[fx:h-1] 44,44' \) \
    -alpha off -compose CopyOpacity -composite -depth 8 -strip "PNG32:$output"
echo "Wrote $output"
