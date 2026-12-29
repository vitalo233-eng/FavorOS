// The neural effects of Favor Cut for the MLT engine.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "module.h"
#include "neural.h"
#include <climits>
#include <cstdio>
#include <cstdlib>
#include <ctime>

extern "C" {
mlt_filter filter_favor_upscale_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_motion_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_person_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_depth_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_colour_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_light_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_faces_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_skin_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_grade_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_sound_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_filter filter_favor_voice_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_transition transition_favor_smooth_init(mlt_profile, mlt_service_type, const char *, char *);
mlt_transition transition_favor_way_init(mlt_profile, mlt_service_type, const char *, char *);

static mlt_properties metadata(mlt_service_type, const char *, void *data)
{
    char file[PATH_MAX];
    snprintf(file, PATH_MAX, "%s/favor/%s", mlt_environment("MLT_DATA"), static_cast<char *>(data));
    return mlt_properties_parse_yaml(file);
}

__attribute__((visibility("default"))) MLT_REPOSITORY
{
    favor::setModels(std::string(mlt_environment("MLT_DATA")) + "/favor");
    MLT_REGISTER(mlt_service_filter_type, "favor_upscale", filter_favor_upscale_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_motion", filter_favor_motion_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_person", filter_favor_person_init);
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_person", metadata, const_cast<char *>("filter_person.yml"));
    MLT_REGISTER(mlt_service_filter_type, "favor_depth", filter_favor_depth_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_colour", filter_favor_colour_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_light", filter_favor_light_init);
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_depth", metadata, const_cast<char *>("filter_depth.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_colour", metadata, const_cast<char *>("filter_colour.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_light", metadata, const_cast<char *>("filter_light.yml"));
    MLT_REGISTER(mlt_service_filter_type, "favor_faces", filter_favor_faces_init);
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_faces", metadata, const_cast<char *>("filter_faces.yml"));
    MLT_REGISTER(mlt_service_filter_type, "favor_skin", filter_favor_skin_init);
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_skin", metadata, const_cast<char *>("filter_skin.yml"));
    MLT_REGISTER(mlt_service_filter_type, "favor_grade", filter_favor_grade_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_sound", filter_favor_sound_init);
    MLT_REGISTER(mlt_service_filter_type, "favor_voice", filter_favor_voice_init);
    MLT_REGISTER(mlt_service_transition_type, "favor_smooth", transition_favor_smooth_init);
    MLT_REGISTER(mlt_service_transition_type, "favor_way", transition_favor_way_init);
    MLT_REGISTER_METADATA(mlt_service_transition_type, "favor_smooth", metadata, const_cast<char *>("transition_smooth.yml"));
    MLT_REGISTER_METADATA(mlt_service_transition_type, "favor_way", metadata, const_cast<char *>("transition_way.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_sound", metadata, const_cast<char *>("filter_sound.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_voice", metadata, const_cast<char *>("filter_voice.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_grade", metadata, const_cast<char *>("filter_grade.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_upscale", metadata, const_cast<char *>("filter_upscale.yml"));
    MLT_REGISTER_METADATA(mlt_service_filter_type, "favor_motion", metadata, const_cast<char *>("filter_motion.yml"));
}
}

namespace favor {

bool exporting()
{
    static const bool file = getenv("FAVOR_CUT_EXPORT") != nullptr;
    return file;
}

void roughFrame() { mlt_properties_set_int(mlt_global_properties(), "favor.rough", 1); }

bool playback(mlt_properties filter, mlt_frame frame)
{
    if (exporting()) return false;
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    const double now = t.tv_sec + t.tv_nsec / 1e9, passed = now - mlt_properties_get_double(filter, "_asked");
    const int at = mlt_frame_get_position(frame), step = std::abs(at - mlt_properties_get_int(filter, "_position"));
    mlt_properties_set_double(filter, "_asked", now);
    mlt_properties_set_int(filter, "_position", at);
    // The same frame once more is asked for by a picture that stands still. A slow card may take its time between two frames of a
    // running film, so a small step forward counts as well.
    return step > 0 && (passed < 0.25 || (passed < 4 && step < 100));
}

} // namespace favor
