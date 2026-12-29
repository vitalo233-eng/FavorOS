// Faces in the picture.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
#include <memory>
#include <vector>

namespace favor {
struct Face {
    float x, y, w, h;   // its box, 0…1 of the picture
    float points[10];   // right eye, left eye, nose, corners of the mouth
    float sure;
    float seen = 1;     // fades when it is not found any more
    int missed = 0;
};
struct FaceLook {
    int mode = 0;       // 0 blurred, 1 mosaic, 2 black, 3 skin
    int who = 0;        // 0 all, 1 all but the main one, 2 only the main one
    float size = 1, amount = 0.6f, texture = 0.6f, even = 0.3f, light = 0, eyes = 0;
};
class FaceMemory
{
public:
    FaceMemory();
    ~FaceMemory();
    struct Data;
    std::unique_ptr<Data> d;
};
bool haveFaces();
std::vector<Face> findFaces(const uint8_t *in, int w, int h, int longSide, float sure = 0.6f);
bool faces(const uint8_t *in, int w, int h, uint8_t *out, const FaceLook &look, FaceMemory &memory, int position, int longSide);
} // namespace favor
