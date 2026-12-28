// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <framework/mlt.h>

namespace favor {
/// The frame is one of many that must come in time. A single frame on a stopped picture, and every frame of an export, is drawn in full.
bool playback(mlt_properties filter, mlt_frame frame);
/// The final film is being made: nothing is spared.
bool exporting();
/// A frame was drawn below full quality; the editor draws it again when the picture stands still.
void roughFrame();
} // namespace favor
