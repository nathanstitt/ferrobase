import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type ChangeEvent = Readonly<{
  text: string;
  revision: Int32;
  eventCount: Int32;
}>;
interface NativeProps extends ViewProps {
  title: string;
  prompt: string;
  text: string;
  disabled?: boolean;
  revision: Int32;
  acknowledgedEvent: Int32;
  onTextChange?: DirectEventHandler<ChangeEvent>;
  onSubmit?: DirectEventHandler<Readonly<{
    revision: Int32;
  }>>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneLinuxSecureField';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxSecureField",
  directEventTypes: {
    topTextChange: {
      registrationName: "onTextChange"
    },
    topSubmit: {
      registrationName: "onSubmit"
    }
  },
  validAttributes: {
    title: true,
    prompt: true,
    text: true,
    disabled: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onTextChange: true,
      onSubmit: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
