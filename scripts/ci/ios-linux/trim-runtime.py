#!/usr/bin/env python3
# Copyright © The Daybrite Project
# SPDX-License-Identifier: MPL-2.0
#
# trim-runtime.py <runtime directory>
#
# Cuts an unpacked iOS simulator runtime down to what a Day app's CI run reads, so it fits the
# Actions cache (10 GB for a repository; the whole runtime is 27 GB). A boot, the conformance
# suite and the Showcase's scripts read about 6,500 of its 588,000 files.
#
# What goes:
#   - Apple's disk image beside the unpacked runtime (`bundle/`), which nothing reads again;
#   - strings in languages the CI does not run in (LANGUAGES);
#   - data files over BIG bytes that are neither code nor listed in KEEP: wallpapers, watch
#     faces, machine-learning models, artwork of apps nobody opens.
# Every Mach-O stays, whatever its size: the pre-translated code is keyed by the set of them.
#
# A page that fails on Linux only, over a missing resource, needs a line in KEEP.

import fnmatch
import os
import re
import sys

BIG = 512 * 1024
LANGUAGES = {"Base", "en", "English", "fr", "French", "ar", "Arabic", "zh_CN", "zh-Hans", "zh_Hans"}
MACH_O = {b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xca\xfe\xba\xbf"}

# Big data files that are read, or that a page, a locale or an iPad may ask for. Paths are
# relative to RuntimeRoot.
KEEP = [
    # the shared cache: the system frameworks themselves
    "System/Library/Caches/com.apple.dyld/*",
    # text: fonts, ICU, tokenizers, keyboards, dictionaries, symbols
    "System/Library/Fonts/*",
    "*/FontServices.framework/*",
    "usr/share/icu/*",
    "usr/share/tokenizer/*",
    "usr/share/langid/*",
    "usr/share/germantok/*",
    "*Keyboard*",
    "*/TextInputUI.framework/*",
    "*/ProofReader.framework/*",
    "*/DataDetectorsCore.framework/*",
    "*/CoreGlyphs*",
    "System/Library/LinguisticData/RequiredAssets_en.bundle/*",
    "System/Library/LinguisticData/RequiredAssets_fr.bundle/*",
    "System/Library/LinguisticData/RequiredAssets_ar.bundle/*",
    "System/Library/LinguisticData/RequiredAssets_zh-Hans.bundle/*",
    "System/Library/LinguisticData/RequiredAssets_mul.bundle/*",
    "System/Library/LinguisticData/th/*",
    # speech (dayscript/speech.yaml)
    "*TextToSpeech*",
    "*SiriTTS*",
    "*/Speech*",
    # drawing
    "*/UIKitCore.framework/*",
    "*/CoreImage.framework/*",
    "*/Metal.framework/*",
    "*/QuartzCore.framework/*",
    "*/RenderBox.framework/*",
    # the home screen, Settings and Safari's shared artwork
    "System/Library/CoreServices/SpringBoard.app/*",
    "System/Library/CoreServices/IconsetResources.bundle/*",
    "System/Library/ExtensionKit/Extensions/MercuryPosterExtension.appex/*",
    "Applications/Preferences.app/*",
    "Applications/MobileSafari.app/*",
    # daemons that read these at boot
    "*/CFNetwork.framework/*",
    "*/CoreLocation.framework/*",
    "*/AppIntentSchemas.framework/*",
    "*/SpotlightResources.framework/*",
    "*/HomeKitDaemon.framework/*",
    "*/HealthUI.framework/*",
    "*/FinanceKit.framework/*",
    "System/Library/Audio/UISounds/*",
]
# Every language's strings are read here at boot, to name file types and folders.
ALL_LANGUAGES = [
    "System/Library/CoreServices/MobileCoreTypes.bundle/*",
    "System/Library/Frameworks/CoreServices.framework/*",
]

KEEP_RE = re.compile("|".join(fnmatch.translate(p) for p in KEEP + ALL_LANGUAGES))
ALL_LANGUAGES_RE = re.compile("|".join(fnmatch.translate(p) for p in ALL_LANGUAGES))
LPROJ_RE = re.compile(r"/([^/]+)\.lproj/")


def is_code(path):
    with open(path, "rb") as f:
        return f.read(4) in MACH_O


def wanted(path, rel, size):
    lproj = LPROJ_RE.search(rel)
    if lproj and lproj.group(1) not in LANGUAGES and not ALL_LANGUAGES_RE.match(rel):
        return False
    return size <= BIG or KEEP_RE.match(rel) is not None or is_code(path)


def main(args):
    if len(args) != 1 or not os.path.isdir(os.path.join(args[0], "RuntimeRoot")):
        sys.exit("usage: trim-runtime.py <runtime directory>")
    top = os.path.realpath(args[0])
    # `RuntimeRoot` is a link into the unpacked image.
    runtime_root = os.path.realpath(os.path.join(top, "RuntimeRoot"))

    kept = [0, 0]
    removed = [0, 0]
    for folder, _, names in os.walk(top, topdown=False):
        in_image = os.path.relpath(folder, top).split(os.sep)[0] == "bundle"
        for name in names:
            path = os.path.join(folder, name)
            if os.path.islink(path) and not in_image:
                continue
            size = os.lstat(path).st_size
            keep = not in_image and wanted(path, os.path.relpath(path, runtime_root), size)
            count = kept if keep else removed
            count[0] += 1
            count[1] += size
            if not keep:
                os.unlink(path)
        if folder != top and not os.listdir(folder):
            os.rmdir(folder)
    print(
        f"kept {kept[0]} files, {kept[1] / 1e9:.1f} GB; "
        f"removed {removed[0]}, {removed[1] / 1e9:.1f} GB"
    )


if __name__ == "__main__":
    main(sys.argv[1:])
