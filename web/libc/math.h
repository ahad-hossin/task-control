#pragma once
#define INFINITY __builtin_inff()
#define NAN __builtin_nanf("")
double fabs(double), floor(double), ceil(double), log(double), log10(double), log2(double), exp(double);
double pow(double, double), sqrt(double), fmod(double, double), trunc(double);
double sin(double), cos(double), tan(double), asin(double), acos(double), atan(double), atan2(double, double);
double sinh(double), cosh(double), tanh(double), asinh(double), acosh(double), atanh(double);
#define isnan(x) __builtin_isnan(x)
#define isinf(x) __builtin_isinf(x)
