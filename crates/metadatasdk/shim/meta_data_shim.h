#pragma once

// C ABI over the Insta360 MetaDataSDK's ins_metadata::MetaDataParser. The
// parser reads the metadata an .insv carries (gyro, GPS, exposure, camera
// identity); the shim caches the parsed streams so Rust can pull them
// sample by sample without re-parsing.

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// One gyro sample (ins::GyroDataItem_t): accelerometer in g, rotation
/// in rad/s, timestamp on the camera clock in microseconds.
typedef struct MdGyroSample {
    int64_t timestamp;
    double acceleration[3];
    double rotation[3];
} MdGyroSample;

/// One GPS fix (ins::GpsDataItem_t).
typedef struct MdGpsSample {
    int64_t timestamp_us;
    double latitude;
    char north_south; ///< 'N' or 'S'
    double longitude;
    char east_west;   ///< 'E' or 'W'
    double altitude;
} MdGpsSample;

/// Create a parser; free it with MdParserFree. NULL on allocation failure.
void* MdParserNew(void);

/// Parse an .insv file (UTF-8 path), caching its gyro and GPS streams.
/// Returns 0 on success, 2 when the parser refused the file.
int MdParse(void* parser, const char* path);

/// The number of cached gyro samples / GPS fixes.
int MdGyroCount(const void* parser);
int MdGpsCount(const void* parser);

/// Copy sample `index` out; returns 0 on success, 1 when out of range.
int MdGetGyro(const void* parser, int index, MdGyroSample* out);
int MdGetGps(const void* parser, int index, MdGpsSample* out);

/// Camera identity strings; owned by the parser, valid until MdParserFree.
const char* MdCameraType(const void* parser);
const char* MdFireWareVersion(const void* parser);
const char* MdSerialNumber(const void* parser);

/// The video's first frame on the camera clock, microseconds (the gyro
/// stream pre-rolls before it); 0 when the parser has none.
int64_t MdFirstTimeStamp(const void* parser);

/// Release the parser.
void MdParserFree(void* parser);

#ifdef __cplusplus
}
#endif