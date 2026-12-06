import type { ViewProps } from 'react-native';
import type { Double } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
interface NativeProps extends ViewProps {
  // the id OneNativeViews reserved for this mount's content view
  contentId: Double;
  // the registry id OneNativeViews returned for a cell source, zero for none, and the
  // item whose cell shows the content
  sourceId: Double;
  item: Double;
  // a fixed height that skips measurement, zero to measure
  height: Double;
  // the height before the first measurement
  estimatedHeight: Double;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneNativeContent';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneNativeContent",
  validAttributes: {
    contentId: true,
    sourceId: true,
    item: true,
    height: true,
    estimatedHeight: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
