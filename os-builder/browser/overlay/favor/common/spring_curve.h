// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_COMMON_SPRING_CURVE_H_
#define FAVOR_COMMON_SPRING_CURVE_H_

namespace favor {

// A damped spring from `from` to `to`, started with `velocity` (units a
// second). It passes the target a little and is at rest after kSpringSeconds.
inline constexpr double kSpringSeconds = 0.35;

double SpringAt(double from, double to, double velocity, double seconds);

}  // namespace favor

#endif  // FAVOR_COMMON_SPRING_CURVE_H_
