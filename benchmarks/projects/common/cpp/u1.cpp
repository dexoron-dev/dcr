#include <array>
#include <numeric>
#include "common.h"
int u1(int x) {std::array<int,4> a{x,x,x,x}; return std::accumulate(a.begin(),a.end(),0)/4 + OFFSET + 1; }
