// The C ABI implementation over ins_metadata::MetaDataParser. See
// meta_data_shim.h for the contract this file keeps.

#include "meta_data_shim.h"

#include <new>
#include <string>
#include <vector>

#include "metaData.h"

namespace {

struct Parser {
    ins_metadata::MetaDataParser parser;
    // Cached at MdParse so the per-sample getters stay cheap; the SDK's
    // getters hand back whole vectors (and strings by value) every call
    // otherwise, which would also dangle across the C ABI.
    std::vector<GyroDataItem_t> gyro;
    std::vector<GpsDataItem_t> gps;
    std::string camera_type;
    std::string fireware_version;
    std::string serial_number;
};

} // namespace

void* MdParserNew() {
    return new (std::nothrow) Parser();
}

int MdParse(void* parser_ptr, const char* path) {
    Parser* parser = static_cast<Parser*>(parser_ptr);
    if (parser == nullptr || path == nullptr) {
        return 1;
    }
    parser->gyro.clear();
    parser->gps.clear();
    try {
        if (!parser->parser.Parse(path)) {
            return 2;
        }
        // A camera without one of the streams reports false; the (empty)
        // vector is still the answer.
        parser->parser.GetGyroData(parser->gyro);
        parser->parser.GetGPSData(parser->gps);
        parser->camera_type = parser->parser.GetCameraType();
        parser->fireware_version = parser->parser.GetFireWareVersion();
        parser->serial_number = parser->parser.GetSerialNumber();
        return 0;
    } catch (...) {
        return 3;
    }
}

int MdGyroCount(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? 0 : static_cast<int>(parser->gyro.size());
}

int MdGpsCount(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? 0 : static_cast<int>(parser->gps.size());
}

int MdGetGyro(const void* parser_ptr, int index, MdGyroSample* out) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    if (parser == nullptr || out == nullptr || index < 0 ||
        static_cast<size_t>(index) >= parser->gyro.size()) {
        return 1;
    }
    const GyroDataItem_t& item = parser->gyro[static_cast<size_t>(index)];
    out->timestamp = item.timestamp;
    for (int i = 0; i < 3; ++i) {
        out->acceleration[i] = item.acceleration[i];
        out->rotation[i] = item.rotation[i];
    }
    return 0;
}

int MdGetGps(const void* parser_ptr, int index, MdGpsSample* out) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    if (parser == nullptr || out == nullptr || index < 0 ||
        static_cast<size_t>(index) >= parser->gps.size()) {
        return 1;
    }
    const GpsDataItem_t& item = parser->gps[static_cast<size_t>(index)];
    out->timestamp_us = item.timestampMs;
    out->latitude = item.latitude;
    out->north_south = item.north_south;
    out->longitude = item.longitude;
    out->east_west = item.east_west;
    out->altitude = item.altitude;
    return 0;
}

const char* MdCameraType(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? nullptr : parser->camera_type.c_str();
}

const char* MdFireWareVersion(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? nullptr : parser->fireware_version.c_str();
}

const char* MdSerialNumber(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? nullptr : parser->serial_number.c_str();
}

int64_t MdFirstTimeStamp(const void* parser_ptr) {
    const Parser* parser = static_cast<const Parser*>(parser_ptr);
    return parser == nullptr ? 0 : parser->parser.GetFirstTimeStamp();
}

void MdParserFree(void* parser_ptr) {
    delete static_cast<Parser*>(parser_ptr);
}