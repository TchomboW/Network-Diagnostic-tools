module network_tool

go 1.26.1

require network_tool/lib v0.0.0-00010101000000-000000000000

require network_tool/tools/performance v0.0.0-00010101000000-000000000000 // indirect

require network_tool/utils v0.0.0-00010101000000-000000000000

replace network_tool/utils => ./utils

replace network_tool/tools/performance => ./tools/performance

replace network_tool/lib => ./lib
