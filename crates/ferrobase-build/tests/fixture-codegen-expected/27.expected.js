import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import type { HostComponent } from 'react-native';
import type { ViewProps } from 'react-native';
import type { Double } from 'react-native/Libraries/Types/CodegenTypes';
export interface NativeProps extends ViewProps {
  contentInsetBottom: Double;
  contentInsetTop: Double;
  applyWorkaroundForContentInsetHitTestBug?: boolean;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneClippingScrollViewDecoratorView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneClippingScrollViewDecoratorView",
  validAttributes: {
    contentInsetBottom: true,
    contentInsetTop: true,
    applyWorkaroundForContentInsetHitTestBug: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
