#!/usr/bin/env python3
"""Assert a screenshot shows a magenta window moved part of the way off the left side of the output."""
import importlib.util
import pathlib
import sys

spec = importlib.util.spec_from_file_location("screenshot", pathlib.Path(__file__).with_name("check-screenshot.py"))
screenshot = importlib.util.module_from_spec(spec)
spec.loader.exec_module(screenshot)


def main():
    px, w, h, ch = screenshot.read_png_rgb(sys.argv[1])
    row = h // 4
    magenta = [px[(row * w + x) * ch] > 180 and px[(row * w + x) * ch + 1] < 120 for x in range(w)]
    shown = sum(magenta)
    print(f"SWIPE_SCREENSHOT {w}x{h} window columns 0..{shown}")
    if magenta != [x < shown for x in range(w)] or not 0.3 * w < shown < 0.8 * w:
        print("FAIL: the window is not where three fingers left it")
        return 1
    print("SWIPE_SCREENSHOT_OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
