// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/common/spring_curve.h"

#include <cmath>

namespace favor {

double SpringAt(double from, double to, double velocity, double seconds) {
  if (seconds <= 0) {
    return from;
  }
  if (seconds >= kSpringSeconds) {
    return to;
  }
  constexpr double kDamping = 0.86;
  constexpr double kFrequency = 21;  // radians a second
  const double decay = kDamping * kFrequency;
  const double wave = kFrequency * std::sqrt(1 - kDamping * kDamping);
  const double x = from - to;
  const double b = (velocity + decay * x) / wave;
  return to + std::exp(-decay * seconds) *
                  (x * std::cos(wave * seconds) + b * std::sin(wave * seconds));
}

}  // namespace favor
