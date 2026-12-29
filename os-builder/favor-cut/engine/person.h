// The person in the picture and everything behind.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
#include <memory>

namespace favor {

struct PersonLook {
    int mode = 1;         // 0 cut out, 1 the background changed, 2 a plain colour behind, 3 the background without the person
    float blur = 0.4f;    // 0…1
    float grow = 0;       // -1…1
    float hard = 0;       // 0…1
    float light = 0;      // -1…1, of the background
    float grey = 0;       // 0…1
    float colour[3] = {0, 0, 0};
};

/// What the network remembers from the frames before; one for every clip.
class PersonMemory
{
public:
    PersonMemory();
    ~PersonMemory();
    struct Data;
    std::unique_ptr<Data> d;
};

bool havePerson();
/// RGBA in, RGBA out, the same size. Position: of the frame in the clip, as neighbours help each other. longSide: at which size the network looks.
bool person(const uint8_t *in, int w, int h, uint8_t *out, const PersonLook &look, PersonMemory &memory, int position, int longSide);
/// The longest side the network manages in time for a picture of this shape; 0: not measured yet.
int personWithin(double ms, int w, int h);
/// Finds out where the network runs best; false while that goes on in the background.
bool personReady(bool wait);

} // namespace favor
